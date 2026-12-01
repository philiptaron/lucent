# Sounds play through libpipewire, connected only while one plays

The spec's `sound-name` and `sound-file` hints ask the server to play a sound, and the `sound` capability tells apps it will, so they don't play their own. Lucent plays them itself, in its own process: shelling out to `pw-play` or `paplay` would fork a process per sound and depend on a tool being installed, and libcanberra, the usual library for event sounds, has had no release since 2012 and reaches PipeWire through its PulseAudio layer. Lucent links libpipewire (the `pipewire` crate) and decodes Ogg Vorbis and WAV, the formats sound themes ship, in Rust (`lewton`, `hound`).

This revisits [ADR-0004](0004-osd-as-a-notification.md)'s reason for not linking libpipewire: a sound is the one thing Lucent can't hand to a system tool without a process per Notification.

## Consequences

- Lucent connects to PipeWire when a Sound starts and disconnects once the last one drains, so an idle or silent Lucent holds no connection. PipeWire's loop is driven from the `calloop` loop through its fd, and stream callbacks run on Lucent's thread (ADR-0003); libpipewire's own real-time data thread runs only while connected.
- Idle exit waits for a playing Sound to end, then for a full grace period, so a short-lived Popup's sound is never cut off.
- A Sound PipeWire never drains is stopped two seconds after its end, so it can't keep Lucent running.
- Sounds are decoded whole before they play, and refused past 30 seconds: an event sound is a second or two, and any sender can name any file.
- libpipewire is a build and run-time dependency of every install. With `[sound] enabled = false`, Lucent never starts PipeWire and doesn't advertise `sound`.
