//! Wires the core to its adapters on a single `calloop` event loop.
//!
//! Lucent itself spawns no threads and runs no async runtime (ADR-0003): the
//! D-Bus fd, the Wayland connection, the expiry timers and, while a Sound
//! plays, PipeWire's loop are all sources on this one loop, which blocks
//! until one of them is ready. libpipewire runs its own data thread while
//! connected; see [`crate::player`].
//!
//! Pango starts its own idle `[pango] fontconfig` helper thread when its
//! font map is first made (at start-up under Idle exit, else for the first
//! Popup), and offers no way to disable it. That thread is
//! Pango's, not Lucent's; with drawing off (`LUCENT_NO_DRAW`) it never starts.

use std::collections::HashMap;
use std::error::Error;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::time::{Duration, Instant};

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken};

use crate::config::Config;
use crate::core::{Core, Effect, Event};
use crate::dbus::{self, DbusAdapter};
use crate::ids::IdStore;
use crate::player::Player;
use crate::sound::{self, Sound};
use crate::wayland::{self, Wayland};
use crate::{debug, error};

/// What the process should do once [`run`] returns.
pub enum Exit {
    /// Ran until there was nothing left to serve.
    Done,
    /// Another daemon owns the bus name; it has been named in the log.
    NameTaken,
}

struct App {
    core: Core,
    dbus: DbusAdapter,
    /// `None` when drawing is off: the core and D-Bus still run unchanged.
    wayland: Option<Wayland>,
    handle: LoopHandle<'static, App>,
    timers: HashMap<u32, RegistrationToken>,
    idle_timer: Option<RegistrationToken>,
    ids: IdStore,
    /// The last id written to `ids`.
    saved_id: u32,
    player: Player,
    /// PipeWire's loop, polled while the player is connected.
    player_source: Option<RegistrationToken>,
    /// Stops whatever still plays when the longest Sound should long have
    /// ended, so a stream PipeWire never drains can't keep Lucent up.
    player_deadline: Option<(Instant, RegistrationToken)>,
    /// Idle exit came while a Sound played; the core is told once it ends.
    exit_deferred: bool,
    exit: bool,
}

/// The libdbus connection fd, borrowed for polling. libdbus owns and closes it.
struct DbusFd(RawFd);

impl AsFd for DbusFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection held by `App`, which
        // outlives every event source on the loop.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

/// PipeWire's loop fd, borrowed for polling. The player owns and closes it,
/// only once this source is gone.
struct LoopFd(RawFd);

impl AsFd for LoopFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the player keeps its connection, and with it this fd, until
        // the source is removed.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

/// How long past its end a Sound may still play before it is stopped.
const SOUND_GRACE: Duration = Duration::from_secs(2);

/// Set (to anything) to run without a compositor, as the bus tests do.
const NO_DRAW: &str = "LUCENT_NO_DRAW";

pub fn run(config: Config) -> Result<Exit, Box<dyn Error>> {
    let no_draw = std::env::var_os(NO_DRAW).is_some();
    // A Lucent started by Idle exit is about to draw a Popup. Creating
    // Pango's font map now sends fontconfig's start-up (its config parse
    // and font list, the bulk of a cold start) to Pango's own thread, where
    // it overlaps the D-Bus and Wayland setup below. A resident Lucent
    // skips it, so an idle one stays as small as before.
    if !no_draw && config.general.idle_exit {
        let _ = pangocairo::FontMap::default();
    }
    let mut dbus = DbusAdapter::connect()?;
    // No pointer without a compositor: let the bus tests click instead.
    #[cfg(feature = "test-hooks")]
    if no_draw {
        dbus.enable_test_hooks();
    }
    if config.sound.enabled {
        dbus.advertise_sounds();
    }
    if let Err(owner) = dbus.acquire_name()? {
        error!(
            "{} is already owned by {owner}; stop it to use Lucent",
            dbus::NAME
        );
        return Ok(Exit::NameTaken);
    }
    debug!("acquired {}", dbus::NAME);

    let mut event_loop: EventLoop<'static, App> = EventLoop::try_new()?;
    let handle = event_loop.handle();
    handle.insert_source(
        Generic::new(DbusFd(dbus.fd()), Interest::READ, Mode::Level),
        |_, _, app: &mut App| {
            app.serve_dbus();
            Ok(if app.exit {
                PostAction::Remove
            } else {
                PostAction::Continue
            })
        },
    )?;

    let ids = IdStore::open();
    let wayland = if no_draw {
        debug!("{NO_DRAW} is set; drawing is off");
        None
    } else {
        let scale = ids.load_scale().unwrap_or(wayland::UNSCALED);
        let (wayland, source) = Wayland::connect(
            config.layout.clone(),
            config.osd.clone(),
            config.theme(),
            scale,
        )?;
        handle.insert_source(source, |(), queue, app: &mut App| {
            let Some(wayland) = app.wayland.as_mut() else {
                return Ok(0);
            };
            let dispatched = queue.dispatch_pending(wayland)?;
            for event in wayland.take_events() {
                let effects = app.core.handle(event);
                app.apply(effects);
            }
            if let Some(wayland) = app.wayland.as_mut() {
                wayland.forget_tokens();
            }
            Ok(dispatched)
        })?;
        Some(wayland)
    };

    let saved_id = ids.load();
    // Popups that expire unseen are kept only where they can be shown again.
    let keep_missed = wayland.as_ref().is_some_and(Wayland::can_show_missed);
    let mut app = App {
        core: Core::with_config(config)
            .resuming_after(saved_id)
            .keeping_missed(keep_missed),
        dbus,
        wayland,
        handle,
        timers: HashMap::new(),
        idle_timer: None,
        ids,
        saved_id,
        player: Player::new(),
        player_source: None,
        player_deadline: None,
        exit_deferred: false,
        exit: false,
    };
    let effects = app.core.handle(Event::Started);
    app.apply(effects);
    // `acquire_name` blocked on the bus and may already have queued requests.
    app.serve_dbus();

    while !app.exit {
        // No timeout: sleep until a source is ready, so idle means no wakeups.
        event_loop.dispatch(None, &mut app)?;
    }
    Ok(Exit::Done)
}

/// With the `test-hooks` feature, sleeps for `LUCENT_TEST_EXIT_PAUSE_MS`, so
/// the bus tests can send a Notify on either side of the name's release.
fn test_exit_pause() {
    #[cfg(feature = "test-hooks")]
    if let Some(ms) = std::env::var("LUCENT_TEST_EXIT_PAUSE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

impl App {
    fn serve_dbus(&mut self) {
        let Self {
            core,
            ids,
            saved_id,
            ..
        } = self;
        let processed = self.dbus.process(|event| {
            let effects = core.handle(event);
            // Saved before the reply leaves, so a Lucent started after this
            // one, by Idle exit or by a crash, never reuses an id.
            if core.last_id() != *saved_id {
                *saved_id = core.last_id();
                ids.save(*saved_id);
            }
            effects
        });
        match processed {
            Ok(effects) => self.apply(effects),
            Err(dbus::Disconnected) => {
                error!("lost the session bus connection");
                self.exit = true;
            }
        }
    }

    /// Releases the bus name, answers what was already routed here, and
    /// exits.
    ///
    /// A Notify sent before the release can still be waiting. It is handed
    /// to the name's next owner rather than shown here, so no Notification
    /// is lost, none lives in a process whose signals clients ignore, and
    /// only the name owner ever hands out ids (ADR-0002).
    fn idle_exit(&mut self) {
        test_exit_pause();
        let released = self.dbus.release_name();
        test_exit_pause();
        self.serve_dbus();
        match released {
            Ok(()) => {
                debug!("idle; exiting");
                if let Some(wayland) = &self.wayland {
                    self.ids.save_scale(wayland.scale_hint());
                }
                self.exit = true;
            }
            // Still the owner, so anything late was shown here: stay, and
            // try again once idle.
            Err(e) => error!("could not release {}, staying: {e}", dbus::NAME),
        }
    }

    /// Finds, decodes and starts `sound`. A Sound that can't play is logged
    /// and skipped: the Notification shows all the same.
    fn play(&mut self, sound: &Sound, theme: &str) {
        let Some(path) = sound::find(sound, theme) else {
            debug!("no sound for {sound:?} in the {theme:?} sound theme");
            return;
        };
        let pcm = match sound::decode(&path) {
            Ok(pcm) => pcm,
            Err(e) => {
                error!("can't play {}: {e}", path.display());
                return;
            }
        };
        let until = Instant::now() + pcm.duration() + SOUND_GRACE;
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let fd = match self.player.play(pcm, &name) {
            Ok(fd) => fd,
            Err(e) => {
                error!("can't play {}: {e}", path.display());
                return;
            }
        };
        debug!("playing {}", path.display());
        if self.player_source.is_none() {
            let source = self.handle.insert_source(
                Generic::new(LoopFd(fd), Interest::READ, Mode::Level),
                |_, _, app: &mut App| {
                    if app.player.dispatch() {
                        return Ok(PostAction::Continue);
                    }
                    // The fd stays open until this source is gone.
                    app.player_source = None;
                    app.handle.insert_idle(|app| {
                        if app.player_source.is_none() {
                            app.player.close();
                        }
                    });
                    app.sounds_ended();
                    Ok(PostAction::Remove)
                },
            );
            match source {
                Ok(token) => self.player_source = Some(token),
                Err(e) => {
                    error!("could not poll PipeWire: {e}");
                    self.player.close();
                    return;
                }
            }
        }
        if self.player_deadline.is_some_and(|(at, _)| at >= until) {
            return;
        }
        let deadline =
            self.handle
                .insert_source(Timer::from_deadline(until), |_, _, app: &mut App| {
                    app.player_deadline = None;
                    debug!("a sound never finished; stopping");
                    if let Some(token) = app.player_source.take() {
                        app.handle.remove(token);
                    }
                    app.player.close();
                    app.sounds_ended();
                    TimeoutAction::Drop
                });
        match deadline {
            Ok(token) => {
                if let Some((_, old)) = self.player_deadline.replace((until, token)) {
                    self.handle.remove(old);
                }
            }
            Err(e) => error!("could not start the sound timer: {e}"),
        }
    }

    /// Nothing plays any more: drop the deadline, and go on with an idle
    /// exit put off for the Sound.
    fn sounds_ended(&mut self) {
        if let Some((_, token)) = self.player_deadline.take() {
            self.handle.remove(token);
        }
        if std::mem::take(&mut self.exit_deferred) {
            let effects = self.core.handle(Event::SoundsEnded);
            self.apply(effects);
        }
    }

    fn apply(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                // Answered by the D-Bus adapter before effects reach here.
                Effect::Accepted(_) => {}
                Effect::Stack(stack) => {
                    debug!("stack now holds {} popup(s)", stack.len());
                    if let Some(wayland) = self.wayland.as_mut() {
                        wayland.show(&stack);
                    }
                }
                Effect::StartTimer { id, after } => {
                    let token = self.handle.insert_source(
                        Timer::from_duration(after),
                        move |_, _, app: &mut App| {
                            app.timers.remove(&id);
                            let effects = app.core.handle(Event::TimerFired(id));
                            app.apply(effects);
                            TimeoutAction::Drop
                        },
                    );
                    match token {
                        Ok(token) => {
                            if let Some(old) = self.timers.insert(id, token) {
                                self.handle.remove(old);
                            }
                        }
                        Err(e) => error!("could not start the timer for {id}: {e}"),
                    }
                }
                Effect::CancelTimer(id) => {
                    if let Some(token) = self.timers.remove(&id) {
                        self.handle.remove(token);
                    }
                }
                Effect::Closed { id, reason } => self.dbus.emit_closed(id, reason),
                Effect::StartIdleTimer { after } => {
                    let token = self.handle.insert_source(
                        Timer::from_duration(after),
                        |_, _, app: &mut App| {
                            app.idle_timer = None;
                            let effects = app.core.handle(Event::IdleTimerFired);
                            app.apply(effects);
                            TimeoutAction::Drop
                        },
                    );
                    match token {
                        Ok(token) => {
                            if let Some(old) = self.idle_timer.replace(token) {
                                self.handle.remove(old);
                            }
                        }
                        Err(e) => error!("could not start the idle timer: {e}"),
                    }
                }
                Effect::CancelIdleTimer => {
                    if let Some(token) = self.idle_timer.take() {
                        self.handle.remove(token);
                    }
                }
                // A Sound cut off by the exit would be cut short mid-play.
                Effect::Exit if self.player.is_playing() => {
                    debug!("idle, but a sound is playing; exiting once it ends");
                    self.exit_deferred = true;
                }
                Effect::Exit => self.idle_exit(),
                Effect::PlaySound { sound, theme } => self.play(&sound, &theme),
                Effect::Missed(count) => {
                    if let Some(wayland) = self.wayland.as_mut() {
                        wayland.show_missed(count);
                    }
                }
                Effect::ActionInvoked { id, key } => {
                    // Lets the app raise its window: Wayland allows that
                    // only with a token from the input that asked for it.
                    if let Some(token) = self.wayland.as_mut().and_then(|w| w.take_token(id)) {
                        self.dbus.emit_activation_token(id, &token);
                    }
                    self.dbus.emit_action_invoked(id, &key);
                }
            }
        }
    }
}
