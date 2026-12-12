//! The notice for an achievement unlocked during the session: a small panel
//! in a top corner (`larp_gpu::overlay::show_notice`) and a short chime.
//!
//! [`unlocked`] only sends the id to a thread of its own, which waits a
//! moment for others reported with it, shows one notice for them (the
//! achievement's number, or how many when there are several), plays the
//! chime and takes the notice away. Nothing of it runs on the title's thread
//! that reported the progress. The chime is made here; no sound ships.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

/// How long ids reported together are gathered into one notice: the title
/// reports each achievement in a request of its own, one after another.
const GATHER: Duration = Duration::from_millis(750);
/// How long a notice stays, and the gap before the next.
const STAY: Duration = Duration::from_secs(6);
const GAP: Duration = Duration::from_millis(400);
/// The ids listed in a notice for several, before "…".
const LISTED: usize = 8;

fn sender() -> &'static Mutex<Option<Sender<u32>>> {
    static SENDER: OnceLock<Mutex<Option<Sender<u32>>>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = channel();
        let started = std::thread::Builder::new()
            .name("larp-achievement-notice".into())
            .spawn(move || run(rx))
            .inspect_err(
                |e| tracing::warn!(%e, "achievements: no thread for the notice, none shown"),
            )
            .is_ok();
        Mutex::new(started.then_some(tx))
    })
}

/// Shows a notice for achievement `id`, after the ones before it.
pub(crate) fn unlocked(id: u32) {
    if let Some(tx) = sender().lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = tx.send(id);
    }
}

fn run(rx: Receiver<u32>) {
    while let Ok(first) = rx.recv() {
        let mut ids = vec![first];
        while let Ok(id) = rx.recv_timeout(GATHER) {
            ids.push(id);
        }
        ids.sort_unstable();
        ids.dedup();
        tracing::info!(count = ids.len(), "achievements: notice shown");
        overlay::show_notice(panel(&ids));
        chime();
        std::thread::sleep(STAY);
        overlay::hide_notice();
        std::thread::sleep(GAP);
    }
}

/// The notice for `ids` (sorted, at least one): the achievement's number,
/// or how many and which.
pub(crate) fn panel(ids: &[u32]) -> Panel {
    use larp_core::i18n::{format, text};
    let (title, detail) = match ids {
        [id] => (
            text("achievements.notice.one").to_owned(),
            format("achievements.row", &[id]),
        ),
        _ => {
            let mut listed: Vec<String> = ids.iter().take(LISTED).map(u32::to_string).collect();
            if ids.len() > LISTED {
                listed.push("…".to_owned());
            }
            (
                format("achievements.notice.many", &[&ids.len()]),
                listed.join(", "),
            )
        }
    };
    Panel {
        columns: 0,
        rows: vec![
            Row {
                band: Band::Plain,
                spans: vec![Span {
                    column: 0,
                    text: title,
                    tone: Tone::Heading,
                }],
            },
            Row {
                band: Band::Plain,
                spans: vec![Span {
                    column: 0,
                    text: detail,
                    tone: Tone::Value,
                }],
            },
        ],
    }
    .fit(24)
}

/// The chime: two short bright notes, 16-bit mono PCM WAV at 44.1 kHz.
pub(crate) fn chime_wav() -> Vec<u8> {
    const RATE: u32 = 44_100;
    // (start s, frequency Hz, length s)
    const NOTES: [(f32, f32, f32); 2] = [(0.0, 1318.5, 0.45), (0.12, 1975.5, 0.6)];
    let length = NOTES.iter().map(|n| n.0 + n.2).fold(0.0f32, f32::max);
    let samples = (length * RATE as f32) as usize;
    let mut mix = vec![0f32; samples];
    for (start, freq, len) in NOTES {
        let first = (start * RATE as f32) as usize;
        let count = (len * RATE as f32) as usize;
        for i in 0..count {
            let Some(s) = mix.get_mut(first + i) else {
                break;
            };
            let t = i as f32 / RATE as f32;
            // A quick attack, then a fall like a struck bell.
            let attack = (t / 0.004).min(1.0);
            let fall = (-t * 6.0 / len).exp();
            let tau = std::f32::consts::TAU;
            let tone = (tau * freq * t).sin() + 0.25 * (tau * 2.0 * freq * t).sin();
            *s += tone * attack * fall * 0.2;
        }
    }
    let data_len = (samples * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // format chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes()); // bytes a second
    out.extend_from_slice(&2u16.to_le_bytes()); // bytes a frame
    out.extend_from_slice(&16u16.to_le_bytes()); // bits a sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in mix {
        out.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes());
    }
    out
}

/// Plays the chime without waiting for it.
fn chime() {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    use windows::core::PCWSTR;
    // Played from memory after the call returns, so it lives as long as the process.
    static WAV: OnceLock<Vec<u8>> = OnceLock::new();
    let wav = WAV.get_or_init(chime_wav);
    // SAFETY: with SND_MEMORY the first argument is a whole WAV image in
    // memory, here one that is never freed or changed.
    let played = unsafe {
        PlaySoundW(
            PCWSTR(wav.as_ptr().cast()),
            None,
            SND_ASYNC | SND_MEMORY | SND_NODEFAULT,
        )
    };
    if !played.as_bool() {
        tracing::debug!("achievements: the chime did not play");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(panel: &Panel) -> Vec<String> {
        panel
            .rows
            .iter()
            .map(|r| r.spans.iter().map(|s| s.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn one_names_its_number_and_several_their_count() {
        let one = texts(&panel(&[12]));
        assert_eq!(one[0], larp_core::i18n::text("achievements.notice.one"));
        assert_eq!(one[1], larp_core::i18n::format("achievements.row", &[&12]));
        let three = texts(&panel(&[3, 15, 31]));
        assert_eq!(
            three[0],
            larp_core::i18n::format("achievements.notice.many", &[&3])
        );
        assert_eq!(three[1], "3, 15, 31");
        let ids: Vec<u32> = (1..=10).collect();
        assert_eq!(texts(&panel(&ids))[1], "1, 2, 3, 4, 5, 6, 7, 8, …");
    }

    #[test]
    fn chime_is_a_pcm_wav() {
        let w = chime_wav();
        // RIFF size is the file less its first 8 bytes; data size is the file less the 44-byte header.
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize + 8,
            w.len()
        );
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([w[20], w[21]]), 1); // PCM
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 44_100);
        assert_eq!(&w[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(w[40..44].try_into().unwrap()) as usize + 44,
            w.len()
        );
        // Whole 16-bit samples, the second note's end (0.12 s + 0.6 s) long.
        let seconds = (w.len() - 44) as f32 / 2.0 / 44_100.0;
        assert_eq!((w.len() - 44) % 2, 0);
        assert!((0.71..0.73).contains(&seconds), "{seconds} s");
    }
}
