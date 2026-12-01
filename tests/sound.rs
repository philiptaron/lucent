//! Sounds: the hints that ask for one, the sound theme that names find their
//! file in, and decoding. Playing them needs PipeWire, which tests don't have.

use std::fs;
use std::path::{Path, PathBuf};

use lucent::sound::{self, Sound, SoundTheme};

#[test]
fn a_file_wins_over_a_name_and_suppress_sound_silences_both() {
    assert_eq!(
        Sound::from_hints(Some("/tmp/ding.oga"), Some("bell"), false),
        Some(Sound::File("/tmp/ding.oga".into()))
    );
    assert_eq!(
        Sound::from_hints(None, Some("bell"), false),
        Some(Sound::Name("bell".into()))
    );
    assert_eq!(
        Sound::from_hints(Some("/tmp/ding.oga"), Some("bell"), true),
        None
    );
    assert_eq!(Sound::from_hints(None, Some(""), false), None);
    assert_eq!(Sound::from_hints(None, None, false), None);
}

#[test]
fn a_sound_file_may_be_a_file_uri() {
    assert_eq!(
        Sound::from_hints(Some("file:///tmp/a%20ding.oga"), None, false),
        Some(Sound::File("/tmp/a ding.oga".into()))
    );
    // Not a file at all: the name is used instead.
    assert_eq!(
        Sound::from_hints(Some("ding"), Some("bell"), false),
        Some(Sound::Name("bell".into()))
    );
}

/// A `sounds` directory holding `files`, each a path under it with the
/// contents given; `index.theme` files among them are written as given too.
fn sounds(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let sounds = dir.path().join("sounds");
    for (path, contents) in files {
        let path = sounds.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    (dir, sounds)
}

const FREEDESKTOP: &str =
    "[Sound Theme]\nName=Default\nDirectories=stereo\n\n[stereo]\nOutputProfile=stereo\n";

fn found(theme: &SoundTheme, name: &str, in_theme: &str, root: &Path) -> Option<String> {
    theme.find(name, in_theme).map(|path| {
        path.strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    })
}

#[test]
fn names_are_found_in_the_theme_then_its_parents_then_freedesktop() {
    let (_dir, root) = sounds(&[
        ("freedesktop/index.theme", FREEDESKTOP),
        ("freedesktop/stereo/bell.oga", ""),
        ("freedesktop/stereo/message.oga", ""),
        ("freedesktop/stereo/dialog-warning.oga", ""),
        (
            "base/index.theme",
            "[Sound Theme]\nDirectories=stereo\n[stereo]\nOutputProfile=stereo\n",
        ),
        ("base/stereo/message.ogg", ""),
        (
            "mine/index.theme",
            "[Sound Theme]\nInherits=base\nDirectories=5.1,stereo\n\
             [5.1]\nOutputProfile=5.1\n[stereo]\nOutputProfile=stereo\n",
        ),
        ("mine/5.1/bell.wav", ""),
        ("mine/stereo/dialog-warning.wav", ""),
    ]);
    let theme = SoundTheme::with_dirs(vec![root.clone()]);

    assert_eq!(
        found(&theme, "dialog-warning", "mine", &root).as_deref(),
        Some("mine/stereo/dialog-warning.wav")
    );
    assert_eq!(
        found(&theme, "message", "mine", &root).as_deref(),
        Some("base/stereo/message.ogg"),
        "a parent's sound"
    );
    assert_eq!(
        found(&theme, "bell", "mine", &root).as_deref(),
        Some("freedesktop/stereo/bell.oga"),
        "5.1 sounds aren't for stereo output"
    );
    assert_eq!(
        found(&theme, "bell", "no-such-theme", &root).as_deref(),
        Some("freedesktop/stereo/bell.oga")
    );
    assert_eq!(found(&theme, "trumpet", "mine", &root), None);
}

#[test]
fn a_name_not_found_is_cut_at_its_last_dash() {
    let (_dir, root) = sounds(&[
        ("freedesktop/index.theme", FREEDESKTOP),
        ("freedesktop/stereo/dialog-warning.oga", ""),
    ]);
    let theme = SoundTheme::with_dirs(vec![root.clone()]);

    assert_eq!(
        found(&theme, "dialog-warning-auth", "freedesktop", &root).as_deref(),
        Some("freedesktop/stereo/dialog-warning.oga")
    );
    assert_eq!(found(&theme, "dialog", "freedesktop", &root), None);
}

#[test]
fn a_theme_can_silence_a_sound() {
    let (_dir, root) = sounds(&[
        ("freedesktop/index.theme", FREEDESKTOP),
        ("freedesktop/stereo/bell.oga", ""),
        (
            "quiet/index.theme",
            "[Sound Theme]\nDirectories=stereo\n[stereo]\nOutputProfile=stereo\n",
        ),
        ("quiet/stereo/bell.disabled", ""),
    ]);
    let theme = SoundTheme::with_dirs(vec![root.clone()]);

    assert_eq!(found(&theme, "bell", "quiet", &root), None);
    assert!(found(&theme, "bell", "freedesktop", &root).is_some());
}

#[test]
fn the_first_directory_holding_a_theme_wins_and_unthemed_sounds_come_last() {
    let (_user, user) = sounds(&[
        ("freedesktop/index.theme", FREEDESKTOP),
        ("freedesktop/stereo/bell.oga", ""),
    ]);
    let (_system, system) = sounds(&[
        ("freedesktop/index.theme", FREEDESKTOP),
        ("freedesktop/stereo/bell.oga", ""),
        ("freedesktop/stereo/message.oga", ""),
        ("whistle.wav", ""),
    ]);
    let theme = SoundTheme::with_dirs(vec![user.clone(), system.clone()]);

    assert_eq!(
        theme.find("bell", "freedesktop"),
        Some(user.join("freedesktop/stereo/bell.oga"))
    );
    assert_eq!(
        theme.find("message", "freedesktop"),
        Some(system.join("freedesktop/stereo/message.oga")),
        "a theme's directories are merged"
    );
    assert_eq!(
        theme.find("whistle", "freedesktop"),
        Some(system.join("whistle.wav"))
    );
}

#[test]
fn decodes_ogg_vorbis() {
    let pcm = sound::decode(Path::new("tests/fixtures/beep.oga")).unwrap();

    assert_eq!((pcm.rate, pcm.channels), (22050, 1));
    assert_eq!(pcm.duration().as_millis(), 250);
    let peak = pcm.samples.iter().fold(0f32, |m, s| m.max(s.abs()));
    // ffmpeg's `sine` source, which made it, plays at an eighth of full scale.
    assert!(
        (0.1..=0.2).contains(&peak),
        "an eighth-scale sine, got {peak}"
    );
}

fn wav(path: &Path, spec: hound::WavSpec, frames: u32) {
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..frames * u32::from(spec.channels) {
        let wave = if i % 2 == 0 { 0.5 } else { -0.5 };
        match spec.sample_format {
            hound::SampleFormat::Float => writer.write_sample(wave).unwrap(),
            hound::SampleFormat::Int => writer
                .write_sample((wave * 2f32.powi(i32::from(spec.bits_per_sample) - 1)) as i32)
                .unwrap(),
        }
    }
    writer.finalize().unwrap();
}

#[test]
fn decodes_wav_at_any_sample_size() {
    let dir = tempfile::tempdir().unwrap();
    for (bits, format) in [
        (16, hound::SampleFormat::Int),
        (24, hound::SampleFormat::Int),
        (32, hound::SampleFormat::Float),
    ] {
        let path = dir.path().join(format!("{bits}.wav"));
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8000,
            bits_per_sample: bits,
            sample_format: format,
        };
        wav(&path, spec, 4000);

        let pcm = sound::decode(&path).unwrap();
        assert_eq!((pcm.rate, pcm.channels), (8000, 2), "{bits} bits");
        assert_eq!(pcm.duration().as_millis(), 500, "{bits} bits");
        assert_eq!(pcm.samples[..2], [0.5, -0.5], "{bits} bits");
    }
}

#[test]
fn refuses_what_isnt_a_short_sound() {
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("long.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 8000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    wav(&long, spec, 8000 * 31);
    assert!(sound::decode(&long).is_err(), "longer than 30 seconds");

    let text = dir.path().join("bell.oga");
    fs::write(&text, "not a sound at all").unwrap();
    assert!(sound::decode(&text).is_err());
    assert!(sound::decode(&dir.path().join("missing.oga")).is_err());
}
