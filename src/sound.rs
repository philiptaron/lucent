//! Sounds a Notification asks for: found in the XDG sound theme and decoded
//! to samples here, played by [`crate::player`].
//!
//! The freedesktop spec (1.3) has three hints for this: `sound-file`, a file
//! to play; `sound-name`, a name from the Sound Naming Specification, found in
//! the sound theme as an icon name is in the icon theme; and `suppress-sound`,
//! which asks for no sound at all, usually because the sender plays its own.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use crate::image::Image;
use crate::xdg;

/// A sound a Notification asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sound {
    /// A name from the sound theme, such as `message-new-instant`.
    Name(String),
    /// A file to play.
    File(PathBuf),
}

impl Sound {
    /// The sound the hints ask for: `suppress-sound` silences any, and a
    /// `sound-file` wins over a `sound-name`, as more specific. A file may
    /// be given as a path or a `file://` URI.
    pub fn from_hints(file: Option<&str>, name: Option<&str>, suppress: bool) -> Option<Self> {
        if suppress {
            return None;
        }
        let file = file.and_then(|f| match Image::from_name(f) {
            Some(Image::File(path)) => Some(Self::File(path)),
            _ => None,
        });
        file.or_else(|| {
            name.filter(|n| !n.is_empty())
                .map(|n| Self::Name(n.to_owned()))
        })
    }
}

/// Samples to play: interleaved, at `rate` frames a second.
#[derive(Debug, Clone, PartialEq)]
pub struct Pcm {
    pub rate: u32,
    pub channels: u32,
    pub samples: Vec<f32>,
}

impl Pcm {
    /// How long it plays.
    pub fn duration(&self) -> std::time::Duration {
        let frames = self.samples.len() as u64 / u64::from(self.channels.max(1));
        std::time::Duration::from_millis(frames * 1000 / u64::from(self.rate.max(1)))
    }
}

/// The longest sound decoded, in seconds of audio: an event sound is a second
/// or two, and a sender can name any file.
const MAX_SECONDS: u64 = 30;

/// The file to play for `sound`, finding a name in `theme`.
pub fn find(sound: &Sound, theme: &str) -> Option<PathBuf> {
    match sound {
        Sound::File(path) => Some(path.clone()),
        Sound::Name(name) => SoundTheme::from_env().find(name, theme),
    }
}

/// The directories sound themes live in: `$XDG_DATA_HOME/sounds`, then
/// `sounds` under each of `$XDG_DATA_DIRS`, as the Sound Theme
/// Specification says.
pub struct SoundTheme {
    dirs: Vec<PathBuf>,
}

impl SoundTheme {
    pub fn from_env() -> Self {
        let data_dirs = std::env::var_os("XDG_DATA_DIRS")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let dirs = xdg::data_home()
            .into_iter()
            .chain(std::env::split_paths(&data_dirs))
            .map(|dir| dir.join("sounds"))
            .collect();
        Self { dirs }
    }

    /// Looks in these `sounds` directories only.
    pub fn with_dirs(dirs: Vec<PathBuf>) -> Self {
        Self { dirs }
    }

    /// The file for `name` in `theme`, its parents, or `freedesktop`, the
    /// fallback every theme has. A name not found is cut at its last dash and
    /// looked up again, so `dialog-warning-auth` falls back to
    /// `dialog-warning`. A theme can silence a sound with a `.disabled` file,
    /// which also stops the fallback.
    pub fn find(&self, name: &str, theme: &str) -> Option<PathBuf> {
        let mut name = name;
        loop {
            match self.find_exact(name, theme) {
                Found::File(path) => return Some(path),
                Found::Disabled => return None,
                Found::Nothing => {}
            }
            name = &name[..name.rfind('-')?];
        }
    }

    fn find_exact(&self, name: &str, theme: &str) -> Found {
        let mut seen = Vec::new();
        let themed = match self.find_in_theme(name, theme, &mut seen) {
            Found::Nothing => self.find_in_theme(name, "freedesktop", &mut seen),
            found => found,
        };
        themed.or_else(|| self.find_unthemed(name))
    }

    /// Looks in `theme`, then its parents (`Inherits`), each theme once.
    fn find_in_theme(&self, name: &str, theme: &str, seen: &mut Vec<String>) -> Found {
        if seen.iter().any(|t| t == theme) {
            return Found::Nothing;
        }
        seen.push(theme.to_owned());
        let Some(index) = self.index(theme) else {
            return Found::Nothing;
        };
        for dir in &self.dirs {
            for subdir in &index.directories {
                let found = lookup(&dir.join(theme).join(subdir), name);
                if !matches!(found, Found::Nothing) {
                    return found;
                }
            }
        }
        for parent in &index.inherits {
            let found = self.find_in_theme(name, parent, seen);
            if !matches!(found, Found::Nothing) {
                return found;
            }
        }
        Found::Nothing
    }

    /// Sounds outside any theme, straight in a `sounds` directory.
    fn find_unthemed(&self, name: &str) -> Found {
        self.dirs
            .iter()
            .map(|dir| lookup(dir, name))
            .find(|found| !matches!(found, Found::Nothing))
            .unwrap_or(Found::Nothing)
    }

    /// The first `index.theme` for `theme`: its stereo directories, then any
    /// without an output profile, and the themes it inherits from.
    fn index(&self, theme: &str) -> Option<Index> {
        let text = self
            .dirs
            .iter()
            .find_map(|dir| std::fs::read_to_string(dir.join(theme).join("index.theme")).ok())?;
        Some(Index::parse(&text))
    }
}

enum Found {
    File(PathBuf),
    Disabled,
    Nothing,
}

impl Found {
    fn or_else(self, f: impl FnOnce() -> Self) -> Self {
        match self {
            Self::Nothing => f(),
            found => found,
        }
    }
}

/// `name` in `dir`: `.disabled` first, then the formats Lucent decodes.
fn lookup(dir: &Path, name: &str) -> Found {
    if dir.join(format!("{name}.disabled")).exists() {
        return Found::Disabled;
    }
    ["oga", "ogg", "wav"]
        .iter()
        .map(|ext| dir.join(format!("{name}.{ext}")))
        .find(|path| path.is_file())
        .map_or(Found::Nothing, Found::File)
}

/// What Lucent reads of a theme's `index.theme`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Index {
    /// Directories for stereo output, then those for no profile in
    /// particular; Lucent plays to whatever PipeWire routes it to.
    directories: Vec<String>,
    inherits: Vec<String>,
}

impl Index {
    fn parse(text: &str) -> Self {
        let mut section = "";
        let mut listed = Vec::new();
        let mut inherits = Vec::new();
        let mut profiles: Vec<(String, String)> = Vec::new();
        for line in text.lines().map(str::trim) {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name;
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let list = || {
                value
                    .split(',')
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
            };
            match (section, key.trim()) {
                ("Sound Theme", "Directories") => listed = list().collect(),
                ("Sound Theme", "Inherits") => inherits = list().collect(),
                (dir, "OutputProfile") => profiles.push((dir.to_owned(), value.trim().to_owned())),
                _ => {}
            }
        }
        let profile = |dir: &String| {
            profiles
                .iter()
                .find(|(d, _)| d == dir)
                .map(|(_, p)| p.as_str())
        };
        let mut directories: Vec<String> = listed
            .iter()
            .filter(|d| profile(d) == Some("stereo"))
            .cloned()
            .collect();
        directories.extend(listed.iter().filter(|d| profile(d).is_none()).cloned());
        Self {
            directories,
            inherits,
        }
    }
}

/// Decodes `path`, an Ogg Vorbis or WAV file, by its contents rather than
/// its name.
pub fn decode(path: &Path) -> Result<Pcm, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(file);
    let mut magic = [0; 4];
    std::io::Read::read_exact(&mut reader, &mut magic).map_err(|e| e.to_string())?;
    std::io::Seek::rewind(&mut reader).map_err(|e| e.to_string())?;
    match &magic {
        b"OggS" => decode_vorbis(reader),
        b"RIFF" => decode_wav(reader),
        _ => Err("neither Ogg Vorbis nor WAV".into()),
    }
}

fn decode_vorbis(reader: BufReader<File>) -> Result<Pcm, String> {
    let mut ogg = lewton::inside_ogg::OggStreamReader::new(reader).map_err(|e| e.to_string())?;
    let rate = ogg.ident_hdr.audio_sample_rate;
    let channels = u32::from(ogg.ident_hdr.audio_channels);
    let limit = limit(rate, channels)?;
    let mut samples = Vec::new();
    while let Some(packet) = ogg.read_dec_packet_itl().map_err(|e| e.to_string())? {
        samples.extend(packet.into_iter().map(|s| f32::from(s) / 32768.0));
        if samples.len() > limit {
            return Err(format!("longer than {MAX_SECONDS} seconds"));
        }
    }
    // The last packet is decoded whole; the stream's final granule position
    // says how many of its frames are sound rather than padding.
    if let Some(frames) = ogg.get_last_absgp() {
        samples.truncate(frames as usize * channels as usize);
    }
    Ok(Pcm {
        rate,
        channels,
        samples,
    })
}

fn decode_wav(reader: BufReader<File>) -> Result<Pcm, String> {
    let wav = hound::WavReader::new(reader).map_err(|e| e.to_string())?;
    let spec = wav.spec();
    let channels = u32::from(spec.channels);
    let limit = limit(spec.sample_rate, channels)?;
    if wav.len() as usize > limit {
        return Err(format!("longer than {MAX_SECONDS} seconds"));
    }
    let samples = match spec.sample_format {
        hound::SampleFormat::Float => wav.into_samples::<f32>().collect::<Result<_, _>>(),
        hound::SampleFormat::Int => {
            let scale = 2f32.powi(i32::from(spec.bits_per_sample) - 1);
            wav.into_samples::<i32>()
                .map(|s| s.map(|s| s as f32 / scale))
                .collect()
        }
    }
    .map_err(|e| e.to_string())?;
    Ok(Pcm {
        rate: spec.sample_rate,
        channels,
        samples,
    })
}

/// The most samples [`MAX_SECONDS`] of audio holds, refusing formats nothing
/// plays.
fn limit(rate: u32, channels: u32) -> Result<usize, String> {
    if rate == 0 || channels == 0 || channels > 8 {
        return Err(format!("{channels} channels at {rate} Hz"));
    }
    Ok((MAX_SECONDS * u64::from(rate) * u64::from(channels)) as usize)
}
