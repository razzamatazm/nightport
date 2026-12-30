//! What a file holds, checked through the recorder with frames and sound
//! made up here. Encoding needs an encoder, so the tests that run one are
//! left out of the ordinary run:
//! `cargo test --release -- --ignored --nocapture record::windows`.

use super::*;
use crate::capture::{FrameInfo, PixelLayout};

const START: i64 = 72_000_000_000;

fn frame(i: i64, fps: i64, size: (u32, u32), fill: impl Fn(usize) -> u8) -> Frame {
    let info = FrameInfo {
        width: size.0,
        height: size.1,
        layout: PixelLayout::Nv12,
        full_range: false,
        matrix: ColorMatrix::Bt709,
        decoded: false,
        normalized: false,
        pts: 0.0,
        arrived: Instant::now(),
    };
    let data = (0..nv12_bytes(size.0 as usize, size.1 as usize)).map(fill).collect();
    Frame::from_pixels(info, Ticks(START + i * 10_000_000 / fps), data)
}

/// Record `seconds` of flat grey with a white flash and a click at each of
/// `marks`, in real time so that nothing is skipped.
fn record(path: &std::path::Path, codec: Codec, seconds: i64, marks: &[i64]) {
    let recorder = Recorder::new();
    let options = Options { fps: 60.0, with_audio: true, codec, ..Default::default() };
    recorder.start(path.into(), options);
    let marked = |ticks: i64, length: i64| marks.iter().any(|m| (0..length).contains(&(ticks - m * 10_000_000)));
    let began = Instant::now();
    for i in 0..seconds * 60 {
        // Half a second left out, between the first mark and the second.
        match i {
            84 => recorder.pause(),
            114 => recorder.resume(),
            _ => {}
        }
        let bright = marked(i * 10_000_000 / 60, 10_000_000 / 60);
        recorder.video(&frame(i, 60, (1280, 720), |_| if bright { 235 } else { 128 }));
        if i % 3 == 2 {
            for block in (i - 2) * 100 / 60..(i + 1) * 100 / 60 {
                let sample = |s: i64| if marked(block * 100_000 + s * 625 / 3, 10_000) { 0.8 } else { 0.0 };
                let samples = (0..480).flat_map(|s| [sample(s); 2]).collect();
                recorder.audio(AudioBlock { time: Ticks(START + block * 100_000), samples });
            }
        }
        std::thread::sleep(Duration::from_micros(i as u64 * 1_000_000 / 60).saturating_sub(began.elapsed()));
    }
    let (tx, rx) = channel();
    recorder.stop(move |result| drop(tx.send(result)));
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), Ok(path.to_path_buf()));
    assert_eq!(recorder.written.load(Ordering::Relaxed) as i64, seconds * 60 - 30);
    assert_eq!(recorder.skipped.load(Ordering::Relaxed), 0);
}

/// Writes a file in each codec to the folder named by `NIGHTPORT_TEST_OUT`, for
/// another program to look at. With the pause, the flashes and the clicks
/// belong at 1, 1.5 and 2.5 s: frames 60, 90 and 150, samples 48000, 72000
/// and 120000.
#[test]
#[ignore]
fn flashes_and_clicks() {
    let folder = PathBuf::from(std::env::var("NIGHTPORT_TEST_OUT").expect("NIGHTPORT_TEST_OUT"));
    record(&folder.join("h264.mp4"), Codec::H264, 5, &[1, 2, 3]);
    record(&folder.join("hevc.mp4"), Codec::Hevc, 5, &[1, 2, 3]);
}

/// Encodes five seconds of 1080p60 noise at each quality and checks the
/// files come out near 0.6 : 1 : 1.5. Compact measures 0.73 on an RTX 3070 Ti:
/// at that rate the encoder overspends for a second after a keyframe of noise.
#[test]
#[ignore]
fn quality_reaches_the_file() {
    let encode = |quality: Quality| -> f64 {
        let path = std::env::temp_dir().join(format!("nightport-quality-{}-{quality:?}.mp4", std::process::id()));
        let recorder = Recorder::new();
        recorder.start(path.clone(), Options { fps: 60.0, quality, codec: Codec::H264, ..Default::default() });
        for i in 0..300i64 {
            // Light noise over a mid grey: busy enough that the encoder spends every bit it is allowed.
            let noise = |p: usize| ((p as u64 + i as u64 * 3_110_400).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 60) as u8;
            recorder.video(&frame(i, 60, (1920, 1080), |p| 120 + noise(p)));
            while matches!(&*recorder.state.lock(), State::Writing(r) if !r.stream.encoder.ready()) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let (tx, rx) = channel();
        recorder.stop(move |result| drop(tx.send(result)));
        rx.recv_timeout(Duration::from_secs(20)).unwrap().unwrap();
        let size = std::fs::metadata(&path).unwrap().len() as f64;
        let _ = std::fs::remove_file(&path);
        size
    };
    let [compact, standard, high] = Quality::ALL.map(encode);
    println!("compact {:.2}, high {:.2} times standard's {standard}", compact / standard, high / standard);
    assert!((compact / standard - 0.6).abs() < 0.15 && (high / standard - 1.5).abs() < 0.15);
}

#[test]
fn a_recording_with_no_frames_says_so() {
    let recorder = Recorder::new();
    recorder.start("never-made.mp4".into(), Options::default());
    assert!(recorder.elapsed().is_some());
    let (tx, rx) = channel();
    recorder.stop(move |result| drop(tx.send(result)));
    assert_eq!(rx.recv().unwrap(), Err("No frames arrived".into()));
    assert!(recorder.elapsed().is_none() && !recorder.busy());
}

#[test]
fn a_file_that_cannot_be_made_is_reported() {
    let recorder = Recorder::new();
    let nowhere = std::env::temp_dir().join("nightport-no-such-folder").join("a.mp4");
    recorder.start(nowhere, Options { fps: 60.0, ..Default::default() });
    recorder.video(&frame(0, 60, (64, 64), |_| 0));
    assert!(recorder.take_failure().is_some());
    assert!(recorder.elapsed().is_none());
}

/// Twenty seconds of recordings of random length, size, codec and pace, two at
/// a time, half of them with the replay buffer: each has to give a file.
#[test]
#[ignore]
fn recordings_start_and_stop_at_random() {
    let until = Instant::now() + Duration::from_secs(20);
    let all: Vec<_> = (0..2u64)
        .map(|t| {
            std::thread::spawn(move || {
                let mut seed = 0x9E3779B97F4A7C15u64 ^ ((t + 1) * u64::from(std::process::id()));
                let mut n = 0;
                while Instant::now() < until {
                    let mut rnd = |m: u64| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        seed % m
                    };
                    let path = std::env::temp_dir().join(format!("nightport-stress-{}-{t}.mp4", std::process::id()));
                    let r = Recorder::new();
                    if rnd(2) == 0 {
                        r.set_replay(Some(ReplayOptions {
                            seconds: 30,
                            fps: 60.0,
                            codec: Codec::Auto,
                            quality: Quality::Standard,
                            with_audio: true,
                            display_aspect: None,
                        }));
                    }
                    r.start(
                        path.clone(),
                        Options {
                            fps: 60.0,
                            with_audio: true,
                            codec: if rnd(2) == 0 { Codec::H264 } else { Codec::Hevc },
                            ..Default::default()
                        },
                    );
                    let size = [(1280, 720), (1920, 1080), (640, 480)][rnd(3) as usize];
                    let pace = rnd(3) * 4;
                    for i in 0..rnd(150) as i64 + 1 {
                        r.video(&frame(i, 60, size, |p| (p as i64 + i) as u8));
                        for b in i * 10 / 6..(i + 1) * 10 / 6 {
                            r.audio(AudioBlock { time: Ticks(START + b * 100_000), samples: vec![0.1; 960] });
                        }
                        std::thread::sleep(Duration::from_millis(pace));
                    }
                    let (tx, rx) = channel();
                    r.stop(move |x| drop(tx.send(x)));
                    rx.recv_timeout(Duration::from_secs(20)).unwrap().unwrap();
                    let _ = std::fs::remove_file(path);
                    n += 1;
                }
                println!("thread {t}: {n} recordings");
            })
        })
        .collect();
    for t in all {
        t.join().unwrap();
    }
}

#[test]
fn a_pause_is_left_out_of_the_timeline() {
    let recorder = Recorder::new();
    let path = std::env::temp_dir().join(format!("nightport-pause-{}.mp4", std::process::id()));
    recorder.start(path.clone(), Options { fps: 60.0, ..Default::default() });
    for i in 0..30 {
        match i {
            10 => recorder.pause(),
            20 => recorder.resume(),
            _ => {}
        }
        recorder.video(&frame(i, 60, (64, 64), |_| 128));
    }
    let State::Writing(recording) = std::mem::replace(&mut *recorder.state.lock(), State::Idle) else {
        panic!("not recording");
    };
    let at = |i: i64| Ticks(START + i * 10_000_000 / 60);
    assert_eq!(recording.stream.timeline.place(at(25)), at(25).minus(at(20).minus(at(10))));
    assert_eq!(recorder.written.load(Ordering::Relaxed), 20);
    drop(recording.finish());
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_change_of_resolution_ends_the_recording() {
    let recorder = Recorder::new();
    let path = std::env::temp_dir().join(format!("nightport-shape-{}.mp4", std::process::id()));
    recorder.start(path.clone(), Options { fps: 60.0, ..Default::default() });
    recorder.video(&frame(0, 60, (640, 480), |_| 128));
    recorder.video(&frame(1, 60, (1280, 720), |_| 128));
    assert_eq!(recorder.take_failure().as_deref(), Some("the resolution changed"));
    assert!(recorder.elapsed().is_none());
    recorder.wait_until_finished(Duration::from_secs(10));
    let _ = std::fs::remove_file(path);
}

/// A codec that cannot be had leaves no file behind. No encoder takes a
/// picture this small, so this holds with or without one.
#[test]
fn a_recording_that_never_began_leaves_no_file() {
    let recorder = Recorder::new();
    let path = std::env::temp_dir().join(format!("nightport-none-{}.mp4", std::process::id()));
    recorder.start(path.clone(), Options { fps: 60.0, ..Default::default() });
    recorder.video(&frame(0, 60, (2, 2), |_| 128));
    let (tx, rx) = channel();
    recorder.stop(move |result| drop(tx.send(result)));
    assert!(rx.recv_timeout(Duration::from_secs(20)).unwrap().is_err());
    assert!(!path.exists());
}
