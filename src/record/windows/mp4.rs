//! Writes an MP4: a picture track and, if any sound comes, a sound track.
//!
//! Nothing is encoded or rearranged here. Compressed pictures and packets
//! of sound go to the file as they arrive, and the tables that describe
//! them follow at the end, so a file is only playable once `finish` ran.

use std::fs::File;
use std::io::{BufWriter, Result, Seek, SeekFrom, Write};
use std::path::Path;

use super::sound::{PACKET, PRIMING};
use crate::capture::{ColorMatrix, Ticks, AUDIO_CHANNELS, AUDIO_RATE};

/// Units per second that pictures are timed in, and the file as a whole.
const PICTURE_SCALE: u32 = 90_000;

/// What the pictures of a file are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    pub hevc: bool,
    pub width: usize,
    pub height: usize,
    /// Shape of a pixel, when not square.
    pub pixel_aspect: Option<(i32, i32)>,
    pub matrix: ColorMatrix,
    /// How long the last picture is shown, in seconds: a frame of the mode.
    pub frame: f64,
}

/// The units of an Annex B stream: the stretches between start codes.
pub fn units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = memchr::memmem::find_iter(data, &[0, 0, 1]).map(|at| at + 3).peekable();
    std::iter::from_fn(move || {
        let from = starts.next()?;
        let to = starts.peek().map_or(data.len(), |next| next - 3);
        // A start code can have a further zero before it, and a unit never ends in one.
        let zeros = data[from..to].iter().rev().take_while(|b| **b == 0).count();
        Some(&data[from..to - zeros])
    })
    .filter(|unit| !unit.is_empty())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// Video, sequence and picture parameters.
    Parameters(u8),
    /// Marks where an access unit begins. The file has its own way to say so.
    Delimiter,
    Other,
}

pub fn kind(unit: &[u8], hevc: bool) -> Kind {
    let number = if hevc { unit[0] >> 1 & 63 } else { unit[0] & 31 };
    match (hevc, number) {
        (true, 32..=34) | (false, 7 | 8) => Kind::Parameters(number),
        (true, 35) | (false, 9) => Kind::Delimiter,
        _ => Kind::Other,
    }
}

/// True if a stream carries the parameters a decoder needs first.
pub fn has_parameters(data: &[u8], hevc: bool) -> bool {
    let first = if hevc { 32 } else { 7 };
    units(data).any(|unit| kind(unit, hevc) == Kind::Parameters(first))
}

/// The box that sets a decoder up: `avcC` or `hvcC`. `None` if a
/// parameter set is missing or too short to describe.
fn configuration(parameters: &[Vec<u8>], hevc: bool) -> Option<Vec<u8>> {
    let of = |number: u8| -> Vec<&Vec<u8>> {
        parameters.iter().filter(|unit| kind(unit, hevc) == Kind::Parameters(number)).collect()
    };
    let list = |out: &mut Vec<u8>, units: &[&Vec<u8>]| {
        for unit in units {
            out.extend((unit.len() as u16).to_be_bytes());
            out.extend(*unit);
        }
    };
    if !hevc {
        let (sequence, picture) = (of(7), of(8));
        let profile = sequence.first()?.get(1..4)?;
        picture.first()?;
        let mut out = vec![1, profile[0], profile[1], profile[2], 0xff, 0xe0 | sequence.len() as u8];
        list(&mut out, &sequence);
        out.push(picture.len() as u8);
        list(&mut out, &picture);
        if matches!(profile[0], 100 | 110 | 122 | 144) {
            // 4:2:0, eight bits each, no extensions: the only thing asked of an encoder here.
            out.extend([0xfd, 0xf8, 0xf8, 0]);
        }
        return Some(out);
    }
    let (video, sequence, picture) = (of(32), of(33), of(34));
    if video.is_empty() || picture.is_empty() {
        return None;
    }
    // The set as coded has a 3 put after every two zeros. Undo that to read the profile.
    let mut plain: Vec<u8> = Vec::new();
    for &byte in sequence.first()?.iter() {
        if byte != 3 || !plain.ends_with(&[0, 0]) {
            plain.push(byte);
        }
    }
    let layers = plain.get(2)?;
    let mut out = vec![1];
    out.extend(plain.get(3..15)?);
    // No known limits on slices or threads, 4:2:0, eight bits each, no fixed rate.
    out.extend([0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0]);
    out.push(((layers >> 1 & 7) + 1) << 3 | (layers & 1) << 2 | 3);
    out.push(3);
    for (number, sets) in [(32u8, video), (33, sequence), (34, picture)] {
        out.push(0x80 | number);
        out.extend((sets.len() as u16).to_be_bytes());
        list(&mut out, &sets);
    }
    Some(out)
}

/// The tables of one track.
#[derive(Default)]
struct Track {
    sizes: Vec<u32>,
    /// Where each run of the track's samples begins, and how many it has.
    chunks: Vec<(u64, u32)>,
}

pub struct Mp4 {
    file: BufWriter<File>,
    /// Where the next byte goes.
    at: u64,
    /// Where the length of the media is to be filled in.
    length_at: u64,
    format: Format,
    parameters: Vec<Vec<u8>>,
    pictures: Track,
    /// When each picture is shown, and which are keyframes, counted from 1.
    times: Vec<u64>,
    keys: Vec<u32>,
    packets: Track,
    /// Samples at the head of the sound that are not to be heard.
    trim: u64,
    /// The track written to last, so that a run goes on.
    last_was_sound: Option<bool>,
}

fn put(out: &mut Vec<u8>, kind: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend([0; 4]);
    out.extend(kind);
    body(out);
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

/// A box with a version and flags.
fn full(out: &mut Vec<u8>, kind: &[u8; 4], version: u8, flags: u32, body: impl FnOnce(&mut Vec<u8>)) {
    put(out, kind, |out| {
        w32(out, u32::from(version) << 24 | flags);
        body(out);
    });
}

fn w16(out: &mut Vec<u8>, v: u16) {
    out.extend(v.to_be_bytes());
}

fn w32(out: &mut Vec<u8>, v: u32) {
    out.extend(v.to_be_bytes());
}

fn w64(out: &mut Vec<u8>, v: u64) {
    out.extend(v.to_be_bytes());
}

/// No rotation and no scaling, in the fixed point the format uses.
fn identity(out: &mut Vec<u8>) {
    for v in [0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000] {
        w32(out, v);
    }
}

/// Runs of equal numbers, as (how many, which).
fn runs(values: impl IntoIterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for value in values {
        match out.last_mut() {
            Some((count, same)) if *same == value => *count += 1,
            _ => out.push((1, value)),
        }
    }
    out
}

impl Mp4 {
    pub fn create(path: &Path, format: Format) -> Result<Self> {
        let mut head = Vec::new();
        put(&mut head, b"ftyp", |out| {
            out.extend(b"isom");
            w32(out, 0x200);
            out.extend(b"isomiso2mp41");
            out.extend(if format.hevc { b"hvc1" } else { b"avc1" });
        });
        // The media, with its length to come as 64 bits.
        w32(&mut head, 1);
        head.extend(b"mdat");
        let length_at = head.len() as u64;
        w64(&mut head, 0);
        let mut file = BufWriter::with_capacity(1 << 20, File::create_new(path)?);
        if let Err(e) = file.write_all(&head) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return Err(e);
        }
        Ok(Self {
            file,
            at: head.len() as u64,
            length_at,
            format,
            parameters: Vec::new(),
            pictures: Track::default(),
            times: Vec::new(),
            keys: Vec::new(),
            packets: Track::default(),
            trim: PRIMING,
            last_was_sound: None,
        })
    }

    fn sample(&mut self, sound: bool, size: usize) {
        let track = if sound { &mut self.packets } else { &mut self.pictures };
        track.sizes.push(size as u32);
        match track.chunks.last_mut() {
            Some((_, count)) if self.last_was_sound == Some(sound) => *count += 1,
            _ => track.chunks.push((self.at, 1)),
        }
        self.last_was_sound = Some(sound);
        self.at += size as u64;
    }

    /// Take the stream's parameters out of `data`, unless they are known.
    pub fn parameters(&mut self, data: &[u8]) {
        if self.parameters.is_empty() {
            let hevc = self.format.hevc;
            let sets = units(data).filter(|unit| matches!(kind(unit, hevc), Kind::Parameters(_)));
            self.parameters = sets.map(<[u8]>::to_vec).collect();
        }
    }

    /// Add the next picture, an Annex B stream, to be shown at `time` from
    /// the start of the file.
    pub fn picture(&mut self, time: Ticks, key: bool, data: &[u8]) -> Result<()> {
        self.parameters(data);
        let hevc = self.format.hevc;
        let mut size = 0;
        for unit in units(data).filter(|unit| kind(unit, hevc) == Kind::Other) {
            self.file.write_all(&(unit.len() as u32).to_be_bytes())?;
            self.file.write_all(unit)?;
            size += 4 + unit.len();
        }
        self.sample(false, size);
        let time = (time.0.max(0) as u64 * u64::from(PICTURE_SCALE) + 5_000_000) / 10_000_000;
        // Two pictures cannot share an instant.
        self.times.push(self.times.last().map_or(time, |last| time.max(last + 1)));
        if key {
            self.keys.push(self.times.len() as u32);
        }
        Ok(())
    }

    /// Add the next packet of sound. The first is where the sound begins,
    /// less what `trim_sound` says.
    pub fn sound(&mut self, packet: &[u8]) -> Result<()> {
        self.file.write_all(packet)?;
        self.sample(true, packet.len());
        Ok(())
    }

    /// How many samples of the sound come before the first picture. As the
    /// encoder starts, that is what it needs to get going.
    pub fn trim_sound(&mut self, samples: u64) {
        self.trim = samples;
    }

    /// Write the tables. The file is whole when this returns.
    pub fn finish(mut self) -> Result<()> {
        let none = |what| Err(std::io::Error::other(what));
        if self.times.is_empty() {
            return none("no pictures reached the file");
        }
        let Some(configuration) = configuration(&self.parameters, self.format.hevc) else {
            return none("the encoder did not describe its pictures");
        };
        let mut moov = Vec::new();
        self.tables(&mut moov, &configuration);
        self.file.write_all(&moov)?;
        // The media's box runs from its length's own header to here.
        let length = self.at - (self.length_at - 8);
        self.file.seek(SeekFrom::Start(self.length_at))?;
        self.file.write_all(&length.to_be_bytes())?;
        self.file.flush()
    }

    fn tables(&self, out: &mut Vec<u8>, configuration: &[u8]) {
        let Format { hevc, width, height, pixel_aspect, matrix, frame } = self.format;
        let created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            // The format counts from 1904.
            .map_or(0, |d| d.as_secs() + 2_082_844_800);
        let last = ((frame * f64::from(PICTURE_SCALE)).round() as u64).max(1);
        let shown = self.times[self.times.len() - 1] - self.times[0] + last;
        // In samples of sound: what there is, and how much of it is heard.
        let held = self.packets.sizes.len() as u64 * PACKET as u64;
        let heard = held.saturating_sub(self.trim) * u64::from(PICTURE_SCALE) / u64::from(AUDIO_RATE);
        let has_sound = heard > 0;

        let track = |out: &mut Vec<u8>, sound: bool, tables: &dyn Fn(&mut Vec<u8>)| {
            let duration = if sound { heard.min(shown) } else { shown };
            put(out, b"trak", |out| {
                full(out, b"tkhd", 1, 3, |out| {
                    w64(out, created);
                    w64(out, created);
                    w32(out, 1 + u32::from(sound));
                    w32(out, 0);
                    w64(out, duration);
                    w64(out, 0);
                    w16(out, 0);
                    w16(out, 0);
                    w16(out, if sound { 0x100 } else { 0 });
                    w16(out, 0);
                    identity(out);
                    let (n, d) = pixel_aspect.unwrap_or((1, 1));
                    let across = (width as u64 * n as u64 * 0x1_0000 / d as u64) as u32;
                    w32(out, if sound { 0 } else { across });
                    w32(out, if sound { 0 } else { (height as u32) << 16 });
                });
                if sound {
                    put(out, b"edts", |out| {
                        full(out, b"elst", 1, 0, |out| {
                            w32(out, 1);
                            w64(out, duration);
                            w64(out, self.trim);
                            w32(out, 0x1_0000);
                        });
                    });
                }
                put(out, b"mdia", |out| {
                    full(out, b"mdhd", 1, 0, |out| {
                        w64(out, created);
                        w64(out, created);
                        w32(out, if sound { AUDIO_RATE } else { PICTURE_SCALE });
                        w64(out, if sound { held } else { shown });
                        // Language: undetermined.
                        w16(out, 0x55c4);
                        w16(out, 0);
                    });
                    full(out, b"hdlr", 0, 0, |out| {
                        w32(out, 0);
                        out.extend(if sound { b"soun" } else { b"vide" });
                        out.extend([0; 12]);
                        out.extend(if sound { &b"Sound\0"[..] } else { &b"Picture\0"[..] });
                    });
                    put(out, b"minf", |out| {
                        if sound {
                            full(out, b"smhd", 0, 0, |out| w32(out, 0));
                        } else {
                            full(out, b"vmhd", 0, 1, |out| w64(out, 0));
                        }
                        put(out, b"dinf", |out| {
                            full(out, b"dref", 0, 0, |out| {
                                w32(out, 1);
                                full(out, b"url ", 0, 1, |_| {});
                            });
                        });
                        put(out, b"stbl", |out| tables(out));
                    });
                });
            });
        };

        put(out, b"moov", |out| {
            full(out, b"mvhd", 1, 0, |out| {
                w64(out, created);
                w64(out, created);
                w32(out, PICTURE_SCALE);
                w64(out, shown);
                w32(out, 0x1_0000);
                w16(out, 0x100);
                out.extend([0; 10]);
                identity(out);
                out.extend([0; 24]);
                w32(out, 3);
            });
            track(out, false, &|out| {
                full(out, b"stsd", 0, 0, |out| {
                    w32(out, 1);
                    put(out, if hevc { b"hvc1" } else { b"avc1" }, |out| {
                        out.extend([0, 0, 0, 0, 0, 0, 0, 1]);
                        out.extend([0; 16]);
                        w16(out, width as u16);
                        w16(out, height as u16);
                        w32(out, 72 << 16);
                        w32(out, 72 << 16);
                        w32(out, 0);
                        w16(out, 1);
                        out.extend([0; 32]);
                        w16(out, 24);
                        w16(out, 0xffff);
                        put(out, if hevc { b"hvcC" } else { b"avcC" }, |out| out.extend(configuration));
                        put(out, b"colr", |out| {
                            out.extend(b"nclx");
                            let (primaries, transfer, matrix) = match matrix {
                                ColorMatrix::Bt709 => (1, 1, 1),
                                ColorMatrix::Bt601 => (6, 6, 6),
                                ColorMatrix::Bt2020 => (9, 14, 9),
                            };
                            w16(out, primaries);
                            w16(out, transfer);
                            w16(out, matrix);
                            // Limited range.
                            out.push(0);
                        });
                        if let Some((n, d)) = pixel_aspect {
                            put(out, b"pasp", |out| (w32(out, n as u32), w32(out, d as u32)).0);
                        }
                    });
                });
                let steps = self.times.windows(2).map(|t| (t[1] - t[0]) as u32).chain([last as u32]);
                durations(out, &runs(steps));
                full(out, b"stss", 0, 0, |out| {
                    w32(out, self.keys.len() as u32);
                    self.keys.iter().for_each(|key| w32(out, *key));
                });
                self.pictures.places(out);
            });
            if has_sound {
                track(out, true, &|out| {
                    full(out, b"stsd", 0, 0, |out| {
                        w32(out, 1);
                        put(out, b"mp4a", |out| {
                            out.extend([0, 0, 0, 0, 0, 0, 0, 1]);
                            w64(out, 0);
                            w16(out, AUDIO_CHANNELS as u16);
                            w16(out, 16);
                            w32(out, 0);
                            w32(out, AUDIO_RATE << 16);
                            full(out, b"esds", 0, 0, |out| out.extend(sound_description()));
                        });
                    });
                    durations(out, &[(self.packets.sizes.len() as u32, PACKET as u32)]);
                    self.packets.places(out);
                });
            }
        });
    }
}

fn durations(out: &mut Vec<u8>, runs: &[(u32, u32)]) {
    full(out, b"stts", 0, 0, |out| {
        w32(out, runs.len() as u32);
        runs.iter().for_each(|(count, step)| (w32(out, *count), w32(out, *step)).0);
    });
}

impl Track {
    /// Which samples are in which run, how large they are, and where the runs are.
    fn places(&self, out: &mut Vec<u8>) {
        let mut groups: Vec<(u32, u32)> = Vec::new();
        for (i, (_, count)) in self.chunks.iter().enumerate() {
            if groups.last().is_none_or(|(_, same)| same != count) {
                groups.push((i as u32 + 1, *count));
            }
        }
        full(out, b"stsc", 0, 0, |out| {
            w32(out, groups.len() as u32);
            groups.iter().for_each(|(first, count)| (w32(out, *first), w32(out, *count), w32(out, 1)).0);
        });
        full(out, b"stsz", 0, 0, |out| {
            w32(out, 0);
            w32(out, self.sizes.len() as u32);
            self.sizes.iter().for_each(|size| w32(out, *size));
        });
        full(out, b"co64", 0, 0, |out| {
            w32(out, self.chunks.len() as u32);
            self.chunks.iter().for_each(|(at, _)| w64(out, *at));
        });
    }
}

/// What a decoder has to know of the sound: AAC-LC at the one rate and
/// number of channels there are.
fn sound_description() -> Vec<u8> {
    const RATE_INDEX: u8 = 3;
    const { assert!(AUDIO_RATE == 48_000 && AUDIO_CHANNELS == 2) };
    let setup = [2 << 3 | RATE_INDEX >> 1, RATE_INDEX << 7 | (AUDIO_CHANNELS as u8) << 3];
    let mut out = vec![0x03, 25, 0, 0, 0, 0x04, 17, 0x40, 0x15, 0, 0, 0];
    w32(&mut out, super::sound::BITRATE);
    w32(&mut out, super::sound::BITRATE);
    out.extend([0x05, 2, setup[0], setup[1], 0x06, 1, 2]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const AVC: [&[u8]; 2] = [&[0x67, 100, 0, 42, 9], &[0x68, 7]];

    fn stream(units: &[&[u8]]) -> Vec<u8> {
        units.iter().flat_map(|unit| [&[0, 0, 0, 1], *unit].concat()).collect()
    }

    #[test]
    fn units_are_what_lies_between_start_codes() {
        let data = [0, 0, 0, 1, 9, 16, 0, 0, 1, 5, 6, 0, 0, 0, 1, 7];
        assert_eq!(units(&data).collect::<Vec<_>>(), [&[9u8, 16][..], &[5, 6], &[7]]);
        assert_eq!(units(&[1, 2, 3]).count(), 0);
    }

    #[test]
    fn a_decoder_is_set_up_from_the_parameters() {
        let sets = AVC.map(<[u8]>::to_vec);
        let made = configuration(&sets, false).unwrap();
        let want =
            [&[1, 100, 0, 42, 0xff, 0xe1, 0, 5][..], AVC[0], &[1, 0, 2], AVC[1], &[0xfd, 0xf8, 0xf8, 0]].concat();
        assert_eq!(made, want);
        assert!(configuration(&sets[..1], false).is_none());

        // HEVC, with a 3 after two zeros inside the profile, which has to be taken out.
        let sequence = [0x42, 1, 1, 1, 0x60, 0, 0, 3, 0, 0xb0, 0, 0, 3, 0, 0, 3, 0, 0x99, 0xa0];
        let sets = [vec![0x40, 1, 12], sequence.to_vec(), vec![0x44, 1, 0xc0]];
        let made = configuration(&sets, true).unwrap();
        assert_eq!(made[..13], [1, 1, 0x60, 0, 0, 0, 0xb0, 0, 0, 0, 0, 0, 0x99]);
        assert_eq!(made[21..23], [0b0000_1111, 3]);
    }

    /// Boxes laid end to end: each one's kind and contents.
    fn boxes(mut data: &[u8]) -> Vec<([u8; 4], &[u8])> {
        let mut out = Vec::new();
        while !data.is_empty() {
            let small = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
            let (head, size) = if small == 1 {
                (16, u64::from_be_bytes(data[8..16].try_into().unwrap()) as usize)
            } else {
                (8, small)
            };
            out.push((data[4..8].try_into().unwrap(), &data[head..size]));
            data = &data[size..];
        }
        out
    }

    fn inside<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Vec<&'a [u8]> {
        path.iter().fold(vec![data], |level, kind| {
            level.iter().flat_map(|d| boxes(d)).filter(|(k, _)| k == *kind).map(|(_, body)| body).collect()
        })
    }

    #[test]
    fn a_file_says_where_everything_is() {
        let path = std::env::temp_dir().join(format!("nightport-mp4-{}.mp4", std::process::id()));
        let format = Format {
            hevc: false,
            width: 1920,
            height: 1080,
            pixel_aspect: Some((4, 3)),
            matrix: ColorMatrix::Bt709,
            frame: 1.0 / 60.0,
        };
        let mut mp4 = Mp4::create(&path, format).unwrap();
        mp4.picture(Ticks(0), true, &stream(&[&[9, 16], AVC[0], AVC[1], &[0x65, 1, 2, 3]])).unwrap();
        mp4.sound(&[7; 10]).unwrap();
        mp4.sound(&[8; 11]).unwrap();
        mp4.sound(&[9; 12]).unwrap();
        mp4.picture(Ticks(166_667), false, &stream(&[&[0x41, 4]])).unwrap();
        mp4.picture(Ticks(333_333), false, &stream(&[&[0x41, 5]])).unwrap();
        mp4.finish().unwrap();
        let file = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(boxes(&file).iter().map(|b| &b.0).collect::<Vec<_>>(), [b"ftyp", b"mdat", b"moov"]);
        let tables = inside(&file, &[b"moov", b"trak", b"mdia", b"minf", b"stbl"]);
        let table = |track: usize, kind: &[u8; 4]| -> Vec<u32> {
            let body = inside(tables[track], &[kind])[0];
            body[4..].chunks(4).map(|v| u32::from_be_bytes(v.try_into().unwrap())).collect()
        };
        assert_eq!(table(0, b"stts"), [1, 3, 1500]);
        assert_eq!(table(0, b"stss"), [1, 1]);
        // Parameters and delimiters are left out; a length stands before each unit.
        assert_eq!(table(0, b"stsz"), [0, 3, 8, 6, 6]);
        assert_eq!(table(0, b"stsc"), [2, 1, 1, 1, 2, 2, 1]);
        assert_eq!(table(1, b"stsz"), [0, 3, 10, 11, 12]);
        let at = |track: usize, chunk: usize| table(track, b"co64")[2 + chunk * 2] as usize;
        assert_eq!(file[at(0, 0)..][..8], [0, 0, 0, 4, 0x65, 1, 2, 3]);
        assert_eq!(file[at(0, 1)..][..12], [0, 0, 0, 2, 0x41, 4, 0, 0, 0, 2, 0x41, 5]);
        assert_eq!(file[at(1, 0)..][..10], [7; 10]);
    }

    #[test]
    fn a_file_with_no_pictures_is_an_error() {
        let path = std::env::temp_dir().join(format!("nightport-mp4-none-{}.mp4", std::process::id()));
        let format =
            Format { hevc: true, width: 64, height: 64, pixel_aspect: None, matrix: ColorMatrix::Bt709, frame: 0.1 };
        assert!(Mp4::create(&path, format).unwrap().finish().is_err());
        let _ = std::fs::remove_file(&path);
    }
}
