use super::*;
use decode::{AudioError, decode};
use std::{
    fs,
    io::Cursor,
    sync::atomic::{AtomicUsize, Ordering},
};

// Reuse the SDK's loopback peer without widening the controller's test API.
#[allow(clippy::duplicate_mod)]
#[path = "../../../../crates/rambler-engine/tests/common/mod.rs"]
mod fixture;

struct AudioFixture(PathBuf);
impl AudioFixture {
    fn new(ext: &str, contents: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sambler-audio-test-{}.{}",
            uuid::Uuid::new_v4(),
            ext
        ));
        fs::write(&path, contents).unwrap();
        Self(path)
    }
}
impl Drop for AudioFixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn wave(tag: u16, rate: u32, bits: u16, channels: u16, data: &[u8]) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    bytes.extend((if tag == 0xfffe { 40_u32 } else { 16 }).to_le_bytes());
    let alignment = channels * (bits / 8);
    bytes.extend(tag.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * u32::from(alignment)).to_le_bytes());
    bytes.extend(alignment.to_le_bytes());
    bytes.extend(bits.to_le_bytes());
    if tag == 0xfffe {
        bytes.extend(22_u16.to_le_bytes());
        bytes.extend(bits.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(b"\x01\0\0\0\0\0\x10\0\x80\0\0\xaa\0\x38\x9b\x71");
    }
    bytes.extend(b"JUNK\x01\0\0\0\x42\0data"); // Odd metadata chunk and pad.
    bytes.extend((data.len() as u32).to_le_bytes());
    bytes.extend(data);
    let size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&size.to_le_bytes());
    bytes
}

fn decode_all(file: &AudioFixture) -> Result<(Option<u64>, u64, Vec<i16>), AudioError> {
    let mut samples = Vec::new();
    let mut known = None;
    let duration = decode(
        &file.0,
        &CancellationToken::new(),
        |ms| {
            known = ms;
            Ok(())
        },
        |chunk| {
            assert!(chunk.len() <= 3200);
            samples.extend(
                chunk
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&pair| i16::from_le_bytes(pair)),
            );
            Ok(())
        },
    )?;
    Ok((known, duration, samples))
}

#[test]
fn wav_pcm_and_float_widths_and_multichannel_mix() {
    for (tag, bits, frames) in [
        (1, 8, vec![128, 192, 192, 0, 128, 64]),
        (
            1,
            16,
            [0_i16, 16384, 16384, -32768, 0, -16384]
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect(),
        ),
        (
            1,
            24,
            vec![
                0, 0, 0, 0, 0, 0x40, 0, 0, 0x40, 0, 0, 0x80, 0, 0, 0, 0, 0, 0xc0,
            ],
        ),
        (
            0xfffe,
            32,
            [0_i32, 1 << 30, 1 << 30, i32::MIN, 0, -(1 << 30)]
                .into_iter()
                .flat_map(i32::to_le_bytes)
                .collect(),
        ),
        (
            3,
            32,
            [f32::NAN, 0.5, 0.5, -2.0, 0.0, -0.5]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect(),
        ),
    ] {
        let file = AudioFixture::new("wav", &wave(tag, 16_000, bits, 3, &frames));
        assert_eq!(
            decode_all(&file).unwrap().2,
            [10923, -16384],
            "tag={tag}, bits={bits}"
        );
    }
}

#[test]
fn wav_resamples_continuously_across_blocks_and_flushes_tail() {
    for rate in [8_000, 22_050, 44_100, 48_000, 96_000] {
        let len = rate / 2 + 13;
        let data: Vec<_> = (0..len)
            .flat_map(|n| {
                ((32767.0
                    * 0.5
                    * (f64::from(n) * std::f64::consts::TAU * 440.0 / f64::from(rate)).sin())
                    as i16)
                    .to_le_bytes()
            })
            .collect();
        let file = AudioFixture::new("wav", &wave(1, rate, 16, 1, &data));
        let (known, actual, output) = decode_all(&file).unwrap();
        assert_eq!(output.len() as u32, len * 16_000 / rate);
        assert_eq!(known, Some(actual));
        let peak = output[100..output.len() - 100]
            .iter()
            .copied()
            .max()
            .unwrap();
        assert!((15_000..18_000).contains(&peak));
        let jumps = output
            .windows(2)
            .map(|p| (i32::from(p[1]) - i32::from(p[0])).abs())
            .max()
            .unwrap();
        assert!(
            jumps < 6000,
            "decoder block introduced a discontinuity at {rate} Hz: {jumps}"
        );
    }
}

#[test]
fn wav_g711_and_double_precision() {
    // Reference values of ITU-T G.711: silence, then the extreme codes.
    let a_law = AudioFixture::new("wav", &wave(6, 16_000, 8, 1, &[0xd5, 0x55, 0xaa, 0x2a]));
    assert_eq!(decode_all(&a_law).unwrap().2, [8, -8, 32256, -32256]);
    let mu_law = AudioFixture::new("wav", &wave(7, 16_000, 8, 1, &[0xff, 0x7f, 0x80, 0x00]));
    assert_eq!(decode_all(&mu_law).unwrap().2, [0, 0, 32124, -32124]);
    let double: Vec<u8> = [0.5, -0.25, f64::NAN, -3.0]
        .into_iter()
        .flat_map(f64::to_le_bytes)
        .collect();
    let double = AudioFixture::new("wav", &wave(3, 16_000, 64, 1, &double));
    assert_eq!(decode_all(&double).unwrap().2, [16384, -8192, 0, -32768]);
    // A-law is an 8-bit code; anything else is not a file we know.
    let odd = AudioFixture::new("wav", &wave(6, 16_000, 16, 1, &[0; 4]));
    assert_eq!(decode_all(&odd), Err(AudioError::Unsupported));
}

#[test]
fn wav_sizes_left_open_by_a_pipe_or_an_interruption_follow_the_file() {
    let samples = [100_i16, 200, 300, 400];
    let data: Vec<u8> = samples.into_iter().flat_map(i16::to_le_bytes).collect();
    let complete = wave(1, 16_000, 16, 1, &data);
    let data_size = complete.len() - data.len() - 4;
    for (riff, chunk) in [
        (u32::MAX, u32::MAX),
        (0, 0),
        (complete.len() as u32 + 1000, data.len() as u32 + 1008),
    ] {
        let mut bytes = complete.clone();
        bytes[4..8].copy_from_slice(&riff.to_le_bytes());
        bytes[data_size..data_size + 4].copy_from_slice(&chunk.to_le_bytes());
        bytes.push(1); // Half a sample, cut by the interruption.
        let file = AudioFixture::new("wav", &bytes);
        let (_, _, output) = decode_all(&file).unwrap();
        assert_eq!(output, samples, "riff={riff:#x} data={chunk:#x}");
    }
}

#[test]
fn only_a_stated_duration_can_refuse_a_file_before_decoding() {
    for (name, stated) in [
        ("réunion.wav", true),
        ("réunion.M4A", true),
        ("réunion.flac", true),
        ("réunion.mp3", false),
        ("réunion.MP3", false),
        ("réunion.aac", false),
        ("réunion.opus", false),
    ] {
        assert_eq!(decode::states_duration(Path::new(name)), stated, "{name}");
    }
}

#[test]
fn wav_rejects_non_audio_and_enforces_both_limits() {
    let truncated = AudioFixture::new("wav", &wave(1, 16000, 16, 1, &[0]));
    let not_wav = AudioFixture::new("wav", b"This is not WAVE audio.");
    let long = AudioFixture::new("wav", &wave(1, 1, 8, 1, &vec![128; 7201]));
    let empty = AudioFixture::new("wav", &wave(1, 16000, 16, 1, &[]));
    let big = AudioFixture::new("wav", &[]);
    fs::OpenOptions::new()
        .write(true)
        .open(&big.0)
        .unwrap()
        .set_len(2 * 1024 * 1024 * 1024 + 1)
        .unwrap();
    for (file, error) in [
        (truncated, AudioError::Empty),
        (not_wav, AudioError::Unsupported),
        (long, AudioError::Duration),
        (empty, AudioError::Empty),
        (big, AudioError::Size),
    ] {
        assert_eq!(decode_all(&file), Err(error));
    }
}

fn ogg_opus() -> Vec<u8> {
    use ogg::writing::{PacketWriteEndInfo as End, PacketWriter};
    let mut encoder =
        opus::Encoder::new(48000, opus::Channels::Stereo, opus::Application::Audio).unwrap();
    let pre_skip = encoder.get_lookahead().unwrap() as u16;
    let mut head = b"OpusHead\x01\x02".to_vec();
    head.extend(pre_skip.to_le_bytes());
    head.extend(48000_u32.to_le_bytes());
    head.extend([0, 0, 0]);
    let mut file = Cursor::new(Vec::new());
    {
        let mut mux = PacketWriter::new(&mut file);
        mux.write_packet(head, 7, End::EndPage, 0).unwrap();
        mux.write_packet(b"OpusTags\0\0\0\0\0\0\0\0".to_vec(), 7, End::EndPage, 0)
            .unwrap();
        let mut packet = [0; 4096];
        for i in 0..5 {
            let frames: Vec<i16> = (0..960)
                .flat_map(|n| {
                    let v = ((f64::from(i * 960 + n) * 0.1).sin() * 12000.0) as i16;
                    [v, v]
                })
                .collect();
            let n = encoder.encode(&frames, &mut packet).unwrap();
            let (end, granule) = if i < 4 {
                (End::NormalPacket, (i + 1) as u64 * 960)
            } else {
                (End::EndStream, 4440)
            };
            mux.write_packet(packet[..n].to_vec(), 7, end, granule)
                .unwrap();
        }
    }
    file.into_inner()
}

#[test]
fn ogg_opus_preskip_tail_and_crc() {
    let bytes = ogg_opus();
    let file = AudioFixture::new("opus", &bytes);
    let (hint, duration, output) = decode_all(&file).unwrap();
    assert_eq!(hint, Some(duration));
    assert_eq!(output.len(), (4440 - 312) / 3);
    assert!(output.iter().any(|sample| sample.unsigned_abs() > 3000));
    let file = AudioFixture::new("ogg", &bytes[..bytes.len() - 1]);
    assert_eq!(decode_all(&file), Err(AudioError::Invalid));
}

/// Rewrites the flags of the last page of `bytes` and its checksum.
fn with_last_page(bytes: &[u8], edit: impl Fn(&mut Vec<u8>)) -> Vec<u8> {
    let start = bytes.windows(4).rposition(|w| w == b"OggS").unwrap();
    let mut page = bytes[start..].to_vec();
    edit(&mut page);
    let mut file = bytes[..start].to_vec();
    file.extend(with_crc(page));
    file
}

fn with_crc(mut page: Vec<u8>) -> Vec<u8> {
    page[22..26].fill(0);
    let mut crc = 0_u32;
    for &byte in &page {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc >> 31 != 0 { 0x04c1_1db7 } else { 0 };
        }
    }
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

#[test]
fn ogg_opus_without_an_eos_page_or_closed_by_an_empty_one() {
    // The page ends exactly on its 5 packets of 20 ms.
    let open = with_last_page(&ogg_opus(), |page| {
        page[5] &= !4;
        page[6..14].copy_from_slice(&4800_u64.to_le_bytes());
    });
    let file = AudioFixture::new("opus", &open);
    let (hint, duration, output) = decode_all(&file).unwrap();
    assert_eq!(output.len(), (4800 - 312) / 3);
    assert_eq!(hint, Some(duration));

    let mut empty = b"OggS\0\x04".to_vec();
    empty.extend(4800_u64.to_le_bytes());
    empty.extend(7_u32.to_le_bytes());
    empty.extend(3_u32.to_le_bytes()); // After OpusHead, OpusTags and the audio.
    empty.extend([0; 5]); // Checksum, then no segment.
    let mut closed = open.clone();
    closed.extend(with_crc(empty.clone()));
    let file = AudioFixture::new("opus", &closed);
    assert_eq!(decode_all(&file).unwrap(), (hint, duration, output.clone()));

    // A damaged empty page is still damage.
    let mut damaged = open;
    damaged.extend(empty);
    let file = AudioFixture::new("opus", &damaged);
    assert_eq!(decode_all(&file), Err(AudioError::Invalid));
}

#[test]
fn silence_is_not_a_gap_but_refusals_are() {
    use rambler_engine::{DictationOutcome as D, NoResultReason, RenderedText, TextProvenance};
    let text = |text: &str| {
        D::UsableText(RenderedText {
            text: text.into(),
            provenance: TextProvenance::HypothesisText,
            intent: None,
            fallback_reason: None,
        })
    };
    let rules = TextRules {
        profile: crate::model::RenderProfile::Faithful,
        ..TextRules::default()
    };
    let note = |outcomes: Vec<D>| recognize::note_from_outcomes(outcomes, &rules);
    let silence = || D::NoResult(NoResultReason::EmptyText);
    assert_eq!(
        note(vec![
            silence(),
            text("Bonjour."),
            D::NoResult(NoResultReason::NoFinals),
            text("Au revoir."),
            silence(),
        ]),
        ("Bonjour. Au revoir.".into(), false)
    );
    for refusal in [
        D::SafetyBlocked,
        D::NeedsReview,
        D::NoResult(NoResultReason::MissingText),
    ] {
        assert_eq!(
            note(vec![text("Bonjour."), refusal.clone(), silence(), refusal]),
            ("Bonjour.\n\n[Passage non transcrit]".into(), true)
        );
    }
}

#[cfg(windows)]
#[test]
fn media_foundation_reads_local_pcm_source_and_respects_end_of_stream() {
    let data: Vec<_> = [4096_i16, 8192]
        .into_iter()
        .cycle()
        .take(4_800 * 2)
        .flat_map(i16::to_le_bytes)
        .collect();
    let file = AudioFixture::new("wav", &wave(1, 48_000, 16, 2, &data));
    let mut native = super::native::MediaFile::open(&file.0, "wav").unwrap();
    assert_eq!(native.duration_ms, Some(100));
    assert_eq!(native.rate, 48_000);
    let mut mono = Vec::new();
    while native.read(&mut mono).unwrap() {}
    assert_eq!(mono, vec![0.1875; 4800]);
}

#[test]
fn registry_rejects_paths_never_picked_or_dropped() {
    use zeroize::Zeroizing;
    let registry = Arc::new(Transcriptions::new(Arc::new(|_, _| {
        panic!("no note was authorized")
    })));
    let file = AudioFixture::new("WAV", &[]);
    let unauthorized = AudioFixture::new("wav", &[]);
    assert!(registry.allow(Path::new("relative.wav")).is_none());
    assert!(registry.allow(&file.0.with_extension("txt")).is_none());
    assert!(registry.allow(&file.0).is_some());
    let credentials = RamblerAccess::new(
        "localhost:1",
        Zeroizing::new("test".into()),
        Zeroizing::new("test".into()),
        Zeroizing::new("test".into()),
    )
    .unwrap();
    let result = registry.start(
        unauthorized.0.to_str().unwrap().into(),
        credentials,
        TextRules::default(),
        String::new(),
        Locale::Fr,
        Arc::new(|_| panic!("no event was authorized")),
    );
    assert_eq!(result.unwrap_err().code, "file-not-authorized");
    assert!(registry.list().is_empty());
}

#[tokio::test]
async fn loopback_segments_save_clean_and_partial_notes_without_broadcasting_text() {
    for fail in [false, true] {
        use fixture::{TestServer, bounded, replies};
        use rambler_protocol::{
            RECOGNITION_RESPONSE, end_request,
            wire::{bytes_field as b, string_field as s, varint_field as v},
        };
        let index = Arc::new(AtomicUsize::new(0));
        let server = TestServer::new({
            let index = index.clone();
            move |request| {
                let i = index.fetch_add(1, Ordering::Relaxed);
                async move {
                    let frames = fixture::drain(request.into_inner()).await;
                    assert_eq!(frames.last().unwrap().as_ref(), end_request());
                    let text = if i == 0 {
                        "Sambler est prêt."
                    } else {
                        "Deuxième passage."
                    };
                    let hypothesis = b(3, &s(1, text).unwrap()).unwrap();
                    let recognition = [v(1, 1).unwrap(), b(3, &hypothesis).unwrap()].concat();
                    let mut result = vec![
                        Ok(bytes::Bytes::from(
                            b(RECOGNITION_RESPONSE, &b(1, &recognition).unwrap()).unwrap(),
                        )),
                        Ok(bytes::Bytes::from_static(b"\x08\x01")),
                    ];
                    // The segment and its second attempt both fail.
                    if fail && i >= 1 {
                        result.push(Err(tonic::Status::unavailable("local fixture")));
                    }
                    Ok(replies(futures_util::stream::iter(result)))
                }
            }
        })
        .await;
        let config = rambler_transport::TransportConfig::loopback(server.address).unwrap();
        let mut profile = rambler_audio::InteractivePcmProfile::default();
        profile.segmentation.segment_budget = Duration::from_millis(300);
        profile.segmentation.pause_search = Duration::ZERO;
        let file = AudioFixture::new("wav", &wave(1, 16_000, 16, 1, &vec![0; 16_000]));
        let job = Arc::new(Job::new(
            "test.wav".into(),
            Arc::new(|view| {
                let json = serde_json::to_string(&view).unwrap();
                assert!(!json.contains("Sambler est prêt"));
                assert!(!json.contains("Deuxième passage"));
            }),
        ));
        let note = Arc::new(Mutex::new(None));
        let sink: NoteSink = {
            let note = note.clone();
            Arc::new(move |title, text| {
                *lock(&note) = Some((title.to_owned(), text.to_owned()));
                Ok("local-note".into())
            })
        };
        let rules = TextRules {
            profile: crate::model::RenderProfile::Faithful,
            ..TextRules::default()
        };
        let outcome = bounded(recognize::run_with_profile(
            file.0.clone(),
            &job,
            config,
            profile,
            rules,
            Locale::Fr,
            sink,
        ))
        .await;
        let view = job.finish(outcome);
        assert_eq!(index.load(Ordering::Relaxed), if fail { 3 } else { 2 });
        assert_eq!(view.note_id.as_deref(), Some("local-note"));
        assert_eq!(view.duration_ms, Some(500));
        assert_eq!(
            view.status,
            if fail { Status::Failed } else { Status::Done }
        );
        let (title, body) = lock(&note).take().unwrap();
        assert_eq!(title, "Transcription · test.wav");
        assert_eq!(
            body,
            if fail {
                "Sambler est prêt.\n\n[Passage non transcrit]"
            } else {
                "Sambler est prêt. Deuxième passage."
            }
        );
        bounded(server.close()).await;
    }
}

#[tokio::test]
async fn cancellation_closes_a_stalled_rpc_without_saving() {
    use fixture::{TestServer, bounded, replies};
    use tokio::sync::Notify;
    let started = Arc::new(Notify::new());
    let server = TestServer::new({
        let started = started.clone();
        move |request| {
            let started = started.clone();
            async move {
                // Wait for clean audio EOF, then leave recognition unfinished.
                fixture::drain(request.into_inner()).await;
                started.notify_one();
                Ok(replies(futures_util::stream::pending()))
            }
        }
    })
    .await;
    let file = AudioFixture::new("wav", &wave(1, 16_000, 16, 1, &vec![0; 16_000]));
    let path = file.0.clone();
    let config = rambler_transport::TransportConfig::loopback(server.address).unwrap();
    let job = Arc::new(Job::new("test.wav".into(), Arc::new(|_| {})));
    let writes = Arc::new(AtomicUsize::new(0));
    let worker = tokio::spawn({
        let job = job.clone();
        let writes = writes.clone();
        async move {
            recognize::run_with_profile(
                path,
                &job,
                config,
                rambler_audio::InteractivePcmProfile::default(),
                TextRules::default(),
                Locale::Fr,
                Arc::new(move |_, _| {
                    writes.fetch_add(1, Ordering::Relaxed);
                    Ok("unexpected-note".into())
                }),
            )
            .await
        }
    });
    bounded(started.notified()).await;
    job.stop();
    let view = job.finish(bounded(worker).await.unwrap());
    assert_eq!(view.status, Status::Cancelled);
    assert_eq!(writes.load(Ordering::Relaxed), 0);
    assert!(view.note_id.is_none());
    bounded(server.close()).await;
}

#[test]
fn ogg_vorbis_reports_unsupported_ogg_codec_with_clear_message() {
    use ogg::writing::{PacketWriteEndInfo as End, PacketWriter};
    let mut buf = Cursor::new(Vec::new());
    {
        let mut mux = PacketWriter::new(&mut buf);
        mux.write_packet(b"\x01vorbis\0\0\0\0".to_vec(), 1, End::EndStream, 0)
            .unwrap();
    }
    let file = AudioFixture::new("ogg", &buf.into_inner());
    let err = decode_all(&file).unwrap_err();
    assert_eq!(err, AudioError::UnsupportedOggCodec);
    assert!(err.to_string().contains("WAV (PCM) ou Ogg Opus"));
    assert!(err.message(Locale::En).contains("WAV (PCM) or Ogg Opus"));
    assert!(
        AudioError::Unsupported
            .to_string()
            .contains("WAV (PCM) ou Ogg Opus")
    );
    assert!(
        AudioError::Unsupported
            .message(Locale::En)
            .contains("WAV (PCM) or Ogg Opus")
    );
}

#[test]
fn fit_note_body_reserves_title_and_gap_within_notes_max_chars() {
    use crate::{
        ipc::NoteInput,
        ports::{ProtectError, Protector},
        storage::{
            DataRoot, Edition,
            notes::{MAX_CHARS, Notes},
        },
    };
    use zeroize::Zeroizing;

    struct NoopProtector;
    impl Protector for NoopProtector {
        fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
            Ok(plain.to_vec())
        }
        fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
            Ok(Zeroizing::new(blob.to_vec()))
        }
    }

    let title = "Transcription · enregistrement-reunion-longue-2026.m4a";
    let mut body = "é".repeat(MAX_CHARS + 50_000);
    let truncated_words = recognize::fit_note_body(title, &mut body, Locale::Fr);
    assert!(truncated_words.is_some());
    assert!(body.ends_with("\n\n[Passage non transcrit]"));
    let mut body_en = "a".repeat(MAX_CHARS + 100);
    assert!(recognize::fit_note_body(title, &mut body_en, Locale::En).is_some());
    assert!(body_en.ends_with("\n\n[Untranscribed segment]"));
    assert!(format!("{title}\n\n{body_en}").chars().count() <= MAX_CHARS);
    let full = format!("{title}\n\n{body}");
    assert!(full.chars().count() <= MAX_CHARS);

    // Must save cleanly into Notes without hitting NotesError::TooLong.
    let dir = std::env::temp_dir().join(format!("sambler-fit-note-{}", uuid::Uuid::new_v4()));
    let root = DataRoot {
        edition: Edition::Portable,
        webview_dir: dir.join("WebView2"),
        dir: dir.clone(),
        ephemeral: true,
    };
    let notes = Notes::new(&root, Arc::new(NoopProtector));
    assert!(
        notes
            .save(NoteInput {
                id: None,
                text: full
            })
            .is_ok()
    );
}

#[tokio::test]
async fn silent_audio_file_reports_no_speech_without_saving_junk_note() {
    use fixture::{TestServer, bounded, replies};
    let server = TestServer::new(move |request| async move {
        let _ = fixture::drain(request.into_inner()).await;
        // Return S3 END with zero recognition hypotheses (silent audio).
        Ok(replies(futures_util::stream::iter(vec![Ok(
            bytes::Bytes::from_static(b"\x08\x01"),
        )])))
    })
    .await;
    let config = rambler_transport::TransportConfig::loopback(server.address).unwrap();
    let file = AudioFixture::new("wav", &wave(1, 16_000, 16, 1, &vec![0; 16_000]));
    let seen_duration = Arc::new(Mutex::new(None));
    let job = Arc::new(Job::new(
        "silence.wav".into(),
        Arc::new({
            let seen_duration = seen_duration.clone();
            move |view| {
                if view.duration_ms.is_some() {
                    *lock(&seen_duration) = view.duration_ms;
                }
            }
        }),
    ));
    let writes = Arc::new(AtomicUsize::new(0));
    let outcome = bounded(recognize::run_with_profile(
        file.0.clone(),
        &job,
        config,
        rambler_audio::InteractivePcmProfile::default(),
        TextRules::default(),
        Locale::Fr,
        Arc::new({
            let writes = writes.clone();
            move |_, _| {
                writes.fetch_add(1, Ordering::Relaxed);
                Ok("junk-note".into())
            }
        }),
    ))
    .await;
    let view = job.finish(outcome);
    // Duration was emitted immediately bypassing the 250 ms throttle.
    assert_eq!(*lock(&seen_duration), Some(500));
    assert_eq!(writes.load(Ordering::Relaxed), 0);
    assert!(view.note_id.is_none());
    assert_eq!(view.status, Status::Failed);
    assert_eq!(
        view.error.as_deref(),
        Some("Aucune parole détectée dans ce fichier.")
    );
    bounded(server.close()).await;
}

#[tokio::test]
async fn an_interrupted_segment_is_sent_again_after_reconnecting() {
    // One failure costs nothing; a segment that fails twice leaves a gap, and
    // the rest of the file still goes through.
    for (failures, requests, status, expected) in [
        (
            1,
            4,
            Status::Done,
            "Passage 9600. Passage 9600. Passage 9600.",
        ),
        (
            2,
            4,
            Status::Failed,
            "Passage 9600.\n\n[Passage non transcrit]\n\nPassage 9600.",
        ),
    ] {
        interrupted_file(failures, requests, status, expected).await;
    }
}

/// The second segment fails `failures` times. The peer answers with the number
/// of PCM bytes that each request carried.
async fn interrupted_file(failures: usize, requests: usize, status: Status, expected: &str) {
    use fixture::{TestServer, bounded, replies};
    use rambler_protocol::{
        RECOGNITION_RESPONSE,
        wire::{bytes_field as b, string_field as s, varint_field as v},
    };
    let index = Arc::new(AtomicUsize::new(0));
    let server = TestServer::new({
        let index = index.clone();
        move |request| {
            let i = index.fetch_add(1, Ordering::Relaxed);
            async move {
                let samples = uploaded_samples(&fixture::drain(request.into_inner()).await);
                if (1..=failures).contains(&i) {
                    // Simulate a transient connection failure on segment 1.
                    return Ok(replies(futures_util::stream::iter(vec![Err(
                        tonic::Status::unavailable("connection dropped"),
                    )])));
                }
                let text = format!("Passage {}.", samples * 2);
                let hypothesis = b(3, &s(1, &text).unwrap()).unwrap();
                let recognition = [v(1, 1).unwrap(), b(3, &hypothesis).unwrap()].concat();
                Ok(replies(futures_util::stream::iter(vec![
                    Ok(bytes::Bytes::from(
                        b(RECOGNITION_RESPONSE, &b(1, &recognition).unwrap()).unwrap(),
                    )),
                    Ok(bytes::Bytes::from_static(b"\x08\x01")),
                ])))
            }
        }
    })
    .await;
    let config = rambler_transport::TransportConfig::loopback(server.address).unwrap();
    let mut profile = rambler_audio::InteractivePcmProfile::default();
    profile.segmentation.segment_budget = Duration::from_millis(300);
    profile.segmentation.pause_search = Duration::ZERO;
    // 900 ms of 16 kHz mono PCM16LE = 28,800 bytes = 3 segments of 300 ms.
    let file = AudioFixture::new("wav", &wave(1, 16_000, 16, 1, &vec![0; 28_800]));
    let job = Arc::new(Job::new("multi.wav".into(), Arc::new(|_| {})));
    let note = Arc::new(Mutex::new(None));
    let sink: NoteSink = {
        let note = note.clone();
        Arc::new(move |title, text| {
            *lock(&note) = Some((title.to_owned(), text.to_owned()));
            Ok("reconnected-note".into())
        })
    };
    let rules = TextRules {
        profile: crate::model::RenderProfile::Faithful,
        ..TextRules::default()
    };
    let outcome = bounded(recognize::run_with_profile(
        file.0.clone(),
        &job,
        config,
        profile,
        rules,
        Locale::Fr,
        sink,
    ))
    .await;
    let view = job.finish(outcome);
    assert_eq!(index.load(Ordering::Relaxed), requests);
    assert_eq!(view.status, status);
    assert_eq!(view.note_id.as_deref(), Some("reconnected-note"));
    assert_eq!(view.duration_ms, Some(900));
    let (_title, body) = lock(&note).take().unwrap();
    assert_eq!(body, expected);
    bounded(server.close()).await;
}

/// 16 kHz samples in the Ogg Opus stream of a request, from its last granule.
fn uploaded_samples(frames: &[bytes::Bytes]) -> u64 {
    use rambler_protocol::{
        AUDIO_DATA,
        wire::{Value, parse_fields},
    };
    let mut ogg = Vec::new();
    for frame in frames {
        for field in parse_fields(frame).unwrap() {
            if let (AUDIO_DATA, Value::Bytes(data)) = (field.number, field.value) {
                for item in parse_fields(&data).unwrap() {
                    if let (1, Value::Bytes(audio)) = (item.number, item.value) {
                        ogg.extend_from_slice(&audio);
                    }
                }
            }
        }
    }
    let head = ogg.windows(8).position(|w| w == b"OpusHead").unwrap();
    let pre_skip = u16::from_le_bytes(ogg[head + 10..][..2].try_into().unwrap());
    let last = ogg.windows(4).rposition(|w| w == b"OggS").unwrap();
    let granule = u64::from_le_bytes(ogg[last + 6..][..8].try_into().unwrap());
    (granule - u64::from(pre_skip)) / 3
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_outage_between_segments_is_waited_out_and_can_be_cancelled() {
    use fixture::{TestServer, replies};
    use rambler_protocol::{
        RECOGNITION_RESPONSE,
        wire::{bytes_field as b, string_field as s, varint_field as v},
    };
    use tokio::net::{TcpListener, TcpStream};
    let server = TestServer::new(|request| async {
        let mut upload = request.into_inner();
        while let Ok(Some(_)) = upload.message().await {}
        // Slow enough for the outage to happen among the segments.
        tokio::time::sleep(Duration::from_millis(10)).await;
        let hypothesis = b(3, &s(1, "Passage.").unwrap()).unwrap();
        let recognition = [v(1, 1).unwrap(), b(3, &hypothesis).unwrap()].concat();
        Ok(replies(futures_util::stream::iter(vec![
            Ok(bytes::Bytes::from(
                b(RECOGNITION_RESPONSE, &b(1, &recognition).unwrap()).unwrap(),
            )),
            Ok(bytes::Bytes::from_static(b"\x08\x01")),
        ])))
    })
    .await;
    let upstream = server.address;
    for cancel in [false, true] {
        // The first connection drops after a while; the next two are refused.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let relay = tokio::spawn({
            let attempts = attempts.clone();
            async move {
                while let Ok((mut client, _)) = listener.accept().await {
                    let attempt = attempts.fetch_add(1, Ordering::Relaxed);
                    if attempt == 1 || attempt == 2 || (cancel && attempt > 0) {
                        continue;
                    }
                    let mut peer = TcpStream::connect(upstream).await.unwrap();
                    let copy = tokio::io::copy_bidirectional(&mut client, &mut peer);
                    if attempt == 0 {
                        let _ = tokio::time::timeout(Duration::from_millis(300), copy).await;
                    } else {
                        let _ = copy.await;
                    }
                }
            }
        });
        let config = rambler_transport::TransportConfig::loopback(address).unwrap();
        let mut profile = rambler_audio::InteractivePcmProfile::default();
        profile.segmentation.segment_budget = Duration::from_millis(300);
        profile.segmentation.pause_search = Duration::ZERO;
        let count = 100;
        let file = AudioFixture::new("wav", &wave(1, 16_000, 16, 1, &vec![0; 9_600 * count]));
        let job = Arc::new(Job::new("outage.wav".into(), Arc::new(|_| {})));
        let note = Arc::new(Mutex::new(None));
        let sink: NoteSink = {
            let note = note.clone();
            Arc::new(move |_, text| {
                *lock(&note) = Some(text.to_owned());
                Ok("note".into())
            })
        };
        if cancel {
            let (job, attempts) = (job.clone(), attempts.clone());
            tokio::spawn(async move {
                while attempts.load(Ordering::Relaxed) < 2 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                job.stop();
            });
        }
        let outcome = tokio::time::timeout(
            Duration::from_secs(60),
            recognize::run_with_profile(
                file.0.clone(),
                &job,
                config,
                profile,
                TextRules {
                    profile: crate::model::RenderProfile::Faithful,
                    ..TextRules::default()
                },
                Locale::Fr,
                sink,
            ),
        )
        .await
        .unwrap();
        let view = job.finish(outcome);
        if cancel {
            assert_eq!(view.status, Status::Cancelled);
            assert!(lock(&note).is_none());
        } else {
            assert_eq!(attempts.load(Ordering::Relaxed), 4);
            assert_eq!(view.status, Status::Done, "{:?}", view.error);
            let body = lock(&note).take().unwrap();
            assert_eq!(body.matches("Passage.").count(), count);
        }
        relay.abort();
    }
    fixture::bounded(server.close()).await;
}

#[cfg(windows)]
#[test]
fn wide_path_for_win32_prefixes_long_drive_and_unc_paths() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let decode_wide = |wide: Vec<u16>| {
        assert_eq!(wide.last(), Some(&0));
        OsString::from_wide(&wide[..wide.len() - 1])
            .to_string_lossy()
            .into_owned()
    };

    let short = Path::new(r"C:\Users\alice\audio.m4a");
    assert_eq!(
        decode_wide(native::wide_path_for_win32(short)),
        r"C:\Users\alice\audio.m4a"
    );

    let long_drive = format!(r"C:/Users/alice/{}/audio.m4a", "dossier/".repeat(35));
    assert!(long_drive.len() >= 240);
    let encoded = decode_wide(native::wide_path_for_win32(Path::new(&long_drive)));
    assert!(encoded.starts_with(r"\\?\C:\Users\alice\"));
    assert!(!encoded.contains('/'));

    let long_unc = format!(r"\\server\share\{}\audio.m4a", "sousdossier\\".repeat(25));
    assert!(long_unc.len() >= 240);
    let encoded_unc = decode_wide(native::wide_path_for_win32(Path::new(&long_unc)));
    assert!(encoded_unc.starts_with(r"\\?\UNC\server\share\"));

    let already = format!(r"\\?\C:\{}\audio.m4a", "x".repeat(260));
    assert_eq!(
        decode_wide(native::wide_path_for_win32(Path::new(&already))),
        already
    );
}

#[cfg(windows)]
#[test]
fn apartment_handles_rpc_e_changed_mode_safely() {
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED,
    };
    std::thread::Builder::new()
        .name("sambler-com-test".into())
        .spawn(|| {
            let sta = native::Apartment::open(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                .expect("STA apartment opens cleanly");
            // Opening MTA on an STA thread returns RPC_E_CHANGED_MODE and must
            // succeed safely without calling CoUninitialize on drop.
            let mta = native::Apartment::open(COINIT_MULTITHREADED)
                .expect("RPC_E_CHANGED_MODE is handled safely");
            drop(mta);
            drop(sta);
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Manual check against the real service (never run by default):
/// `SAMBLER_REAL_AUDIO=<absolute path> cargo test real_service_file -- --ignored --nocapture`
/// with the `RAMBLER_*` access in the environment.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "calls the real Rambler service"]
async fn real_service_file_transcription_creates_a_note() {
    let Some(path) = std::env::var_os("SAMBLER_REAL_AUDIO") else {
        return;
    };
    let access = crate::rambler::RamblerAccess::from_environment()
        .expect("valid access")
        .expect("RAMBLER_* access in the environment");
    let job = Arc::new(Job::new("real.wav".into(), Arc::new(|_| {})));
    let saved: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
    let sink_saved = saved.clone();
    let outcome = recognize::run(
        PathBuf::from(path),
        &job,
        access,
        TextRules::default(),
        String::new(),
        Locale::Fr,
        Arc::new(move |title: &str, text: &str| {
            *sink_saved.lock().unwrap() = Some(format!("{title}\n\n{text}"));
            Ok("real-note".into())
        }),
    )
    .await;
    let view = job.finish(outcome);
    println!(
        "status={:?} words={} duration_ms={:?} note={:?} error={:?}",
        view.status, view.words, view.duration_ms, view.note_id, view.error
    );
    println!("note text: {:?}", saved.lock().unwrap());
    assert_eq!(view.status, Status::Done);
    assert!(view.words > 0);
}
