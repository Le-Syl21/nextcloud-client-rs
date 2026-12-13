// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The Talk call ringtone (`NotificationSoundPlayer`, v35.0.5): a WAV
//! played a number of times, until stopped.
//!
//! - Windows: `PlaySoundW` from memory, looped, stopped after the loops
//!   (upstream uses XAudio2 with a loop count);
//! - Linux: libcanberra's `phone-incoming-call` sound-theme event, as
//!   upstream, through `canberra-gtk-play` when installed, else the WAV
//!   through `pw-play`, `paplay`, `aplay` or `ffplay`;
//! - macOS: the WAV through `afplay` (upstream: `NSSound`).
//!
//! Without a player the call rings silently: the dialog still shows.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The length of a PCM WAV (its byte rate and the bytes after the
/// 44-byte header); 5 s when the header is not one.
pub fn wav_duration(wav: &[u8]) -> Duration {
    let rate = wav
        .get(28..32)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .unwrap_or(0);
    if !wav.starts_with(b"RIFF") || rate == 0 || wav.len() < 44 {
        return Duration::from_secs(5);
    }
    Duration::from_secs_f64((wav.len() - 44) as f64 / f64::from(rate))
}

/// A ringtone playing; it stops when dropped.
pub struct Ringtone {
    stop: Arc<AtomicBool>,
}

impl Ringtone {
    /// Plays `wav` `loops` times on a thread of its own.
    pub fn play(wav: &'static [u8], loops: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let total = wav_duration(wav) * loops.max(1);
        let _ = std::thread::Builder::new()
            .name("ringtone".to_owned())
            .spawn(move || run(wav, loops.max(1), total, &flag));
        Self { stop }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for Ringtone {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Waits until `total` passed or the ringtone was stopped.
#[cfg(windows)]
fn wait(total: Duration, stop: &AtomicBool) {
    let end = std::time::Instant::now() + total;
    while !stop.load(Ordering::SeqCst) && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(windows)]
fn run(wav: &'static [u8], _loops: u32, total: Duration, stop: &AtomicBool) {
    use windows_sys::Win32::Media::Audio::{
        PlaySoundW, SND_ASYNC, SND_LOOP, SND_MEMORY, SND_NODEFAULT,
    };
    // SAFETY: with SND_MEMORY the first argument points to a whole WAV
    // image in memory; `wav` is `'static`, so it outlives the asynchronous
    // playback. No module handle is needed.
    let ok = unsafe {
        PlaySoundW(
            wav.as_ptr().cast(),
            std::ptr::null_mut(),
            SND_MEMORY | SND_ASYNC | SND_LOOP | SND_NODEFAULT,
        )
    };
    if ok == 0 {
        log::warn!(target: "nextcloud.gui.notificationsoundplayer.windows", "PlaySoundW failed");
        return;
    }
    wait(total, stop);
    // SAFETY: a null sound stops the sound this process plays; no pointer
    // is read.
    unsafe { PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0) };
}

#[cfg(unix)]
fn run(wav: &'static [u8], loops: u32, _total: Duration, stop: &AtomicBool) {
    use std::process::{Command, Stdio};
    let file = std::env::temp_dir().join("nc-client-call-notification.wav");
    if std::fs::metadata(&file).map(|m| m.len()).ok() != Some(wav.len() as u64)
        && std::fs::write(&file, wav).is_err()
    {
        return;
    }
    let file = file.to_string_lossy().into_owned();
    let players: Vec<Vec<String>> = if cfg!(target_os = "macos") {
        vec![vec!["afplay".into(), file]]
    } else {
        vec![
            vec![
                "canberra-gtk-play".into(),
                "-i".into(),
                "phone-incoming-call".into(),
            ],
            vec!["pw-play".into(), file.clone()],
            vec!["paplay".into(), file.clone()],
            vec!["aplay".into(), "-q".into(), file.clone()],
            vec![
                "ffplay".into(),
                "-nodisp".into(),
                "-autoexit".into(),
                "-loglevel".into(),
                "quiet".into(),
                file,
            ],
        ]
    };
    'players: for p in &players {
        for round in 0..loops {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let Ok(mut child) = Command::new(&p[0])
                .args(&p[1..])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                continue 'players;
            };
            let status = loop {
                if stop.load(Ordering::SeqCst) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                match child.try_wait() {
                    Ok(Some(s)) => break Some(s),
                    Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                    Err(_) => break None,
                }
            };
            // a player that fails at once: the next one
            if round == 0 && !status.is_some_and(|s| s.success()) {
                continue 'players;
            }
        }
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_duration_from_the_header() {
        let mut wav = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        wav.resize(28, 0);
        wav.extend_from_slice(&176_400u32.to_le_bytes());
        wav.resize(44 + 176_400 * 2, 0);
        assert_eq!(wav_duration(&wav), Duration::from_secs(2));
        assert_eq!(wav_duration(b"nope"), Duration::from_secs(5));
    }

    /// Plays the ringtone for real (`NCRS_RINGTONE_PLAY=path.wav`), then
    /// stops it after 3 s.
    #[test]
    fn plays_and_stops() {
        let Some(path) = std::env::var_os("NCRS_RINGTONE_PLAY") else {
            return;
        };
        let wav: &'static [u8] = Box::leak(std::fs::read(path).unwrap().into_boxed_slice());
        let r = Ringtone::play(wav, 9);
        std::thread::sleep(Duration::from_secs(3));
        r.stop();
        std::thread::sleep(Duration::from_millis(500));
    }
}
