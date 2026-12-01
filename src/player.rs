//! Plays decoded [`Pcm`] through PipeWire, on Lucent's one event loop.
//!
//! Lucent connects to PipeWire only while a sound plays, and lets go once the
//! last one has drained, so an idle Lucent holds no connection, and a Lucent
//! that never plays one never starts PipeWire at all. PipeWire's own loop is
//! driven from Lucent's `calloop` loop, through its fd (ADR-0003); its
//! streams call back on that thread. While connected, libpipewire runs a
//! thread of its own for its real-time data loop, as every PipeWire client
//! does.

use std::cell::Cell;
use std::os::fd::{AsRawFd, RawFd};
use std::rc::Rc;

use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;

use crate::debug;
use crate::sound::Pcm;

/// Bytes in one sample: 32-bit float.
const SAMPLE_SIZE: usize = 4;

/// The sounds playing now, on a connection made for them.
#[derive(Default)]
pub struct Player {
    conn: Option<Conn>,
}

// Fields drop in order: the streams before the core they were made on, and
// the loop last.
struct Conn {
    playing: Vec<Playing>,
    core: pw::core::CoreRc,
    loop_: pw::loop_::LoopRc,
}

struct Playing {
    // Removes its hook from the stream, so it goes first.
    _listener: pw::stream::StreamListener<Feed>,
    _stream: pw::stream::StreamRc,
    done: Rc<Cell<bool>>,
}

/// What a stream's callbacks work through.
struct Feed {
    pcm: Pcm,
    /// The next sample to write.
    at: usize,
    /// Asked PipeWire to drain once every sample was written.
    draining: bool,
    done: Rc<Cell<bool>>,
}

impl Player {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a sound is playing.
    pub fn is_playing(&self) -> bool {
        self.conn.as_ref().is_some_and(|c| !c.playing.is_empty())
    }

    /// Starts playing `pcm`, named `name` for PipeWire's tools, connecting
    /// first if need be. Returns the fd of PipeWire's loop: poll it and call
    /// [`Self::dispatch`] when it is readable. It stays open until
    /// [`Self::close`].
    pub fn play(&mut self, pcm: Pcm, name: &str) -> Result<RawFd, pw::Error> {
        if self.conn.is_none() {
            pw::init();
            let loop_ = pw::loop_::LoopRc::new(None)?;
            let context = pw::context::ContextRc::new(&loop_, None)?;
            // The core keeps the context alive.
            let core = context.connect_rc(None)?;
            debug!("connected to PipeWire");
            self.conn = Some(Conn {
                playing: Vec::new(),
                core,
                loop_,
            });
        }
        let conn = self.conn.as_mut().expect("connected above");
        conn.playing.push(start(&conn.core, pcm, name)?);
        Ok(conn.loop_.fd().as_raw_fd())
    }

    /// Runs PipeWire's callbacks that are due and lets go of sounds that have
    /// finished. Returns whether any still play.
    pub fn dispatch(&mut self) -> bool {
        let Some(conn) = &mut self.conn else {
            return false;
        };
        conn.loop_.iterate(pw::loop_::Timeout::None);
        conn.playing.retain(|p| !p.done.get());
        !conn.playing.is_empty()
    }

    /// Stops any sound still playing and disconnects, closing the loop's fd.
    pub fn close(&mut self) {
        if self.conn.take().is_some() {
            debug!("disconnected from PipeWire");
        }
    }
}

/// A stream on `core` playing `pcm`.
fn start(core: &pw::core::CoreRc, pcm: Pcm, name: &str) -> Result<Playing, pw::Error> {
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "lucent",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            // Sorted with other event sounds by the session manager's policy.
            *pw::keys::MEDIA_ROLE => "Notification",
            *pw::keys::MEDIA_NAME => name,
            *pw::keys::APP_NAME => "Lucent",
        },
    )?;
    let format = format(&pcm);
    let done = Rc::new(Cell::new(false));
    let feed = Feed {
        pcm,
        at: 0,
        draining: false,
        done: done.clone(),
    };
    let listener = stream
        .add_local_listener_with_user_data(feed)
        .process(process)
        .drained(|_, feed| feed.done.set(true))
        .state_changed(|_, feed, _, state| {
            if let pw::stream::StreamState::Error(e) = state {
                debug!("a sound stopped: {e}");
                feed.done.set(true);
            }
        })
        .register()?;
    let mut params = [Pod::from_bytes(&format).expect("a serialized pod is a pod")];
    stream.connect(
        spa::utils::Direction::Output,
        None,
        // Not RT_PROCESS: `process` runs on Lucent's thread, from `dispatch`.
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    Ok(Playing {
        _listener: listener,
        _stream: stream,
        done,
    })
}

/// Fills the next buffer, and asks for a drain after the last sample.
fn process(stream: &pw::stream::Stream, feed: &mut Feed) {
    if feed.draining {
        return;
    }
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let requested = buffer.requested() as usize;
    let channels = feed.pcm.channels as usize;
    let stride = SAMPLE_SIZE * channels;
    let data = &mut buffer.datas_mut()[0];
    let mut frames = 0;
    if let Some(slice) = data.data() {
        let left = (feed.pcm.samples.len() - feed.at) / channels;
        frames = (slice.len() / stride).min(left);
        if requested > 0 {
            frames = frames.min(requested);
        }
        let samples = &feed.pcm.samples[feed.at..feed.at + frames * channels];
        for (out, sample) in slice
            .as_chunks_mut::<SAMPLE_SIZE>()
            .0
            .iter_mut()
            .zip(samples)
        {
            out.copy_from_slice(&sample.to_le_bytes());
        }
        feed.at += frames * channels;
    }
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = stride as i32;
    *chunk.size_mut() = (frames * stride) as u32;
    drop(buffer);
    if feed.at + channels > feed.pcm.samples.len() {
        feed.draining = true;
        if stream.flush(true).is_err() {
            feed.done.set(true);
        }
    }
}

/// The one format `pcm` is offered in: 32-bit float at its own rate, which
/// PipeWire converts to the device's.
fn format(pcm: &Pcm) -> Vec<u8> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(pcm.rate);
    info.set_channels(pcm.channels);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    match pcm.channels {
        1 => position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO,
        2 => {
            position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
            position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
        }
        // Left unpositioned, for PipeWire's default layout.
        _ => {}
    }
    info.set_position(position);
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::sys::SPA_TYPE_OBJECT_Format,
            id: spa::sys::SPA_PARAM_EnumFormat,
            properties: info.into(),
        }),
    )
    .expect("an audio format serializes")
    .0
    .into_inner()
}
