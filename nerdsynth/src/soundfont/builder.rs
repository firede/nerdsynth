//! Building a SoundFont from PCM audio in memory.
//!
//! The builder checks what it was given, writes a SoundFont 2 file and, to
//! build, hands that file to the reader: a built SoundFont is exactly what
//! loading its saved file gives. Nothing here panics on any input.

use std::collections::HashSet;
use std::fmt;
use std::io::{self, Write};

use super::parse::{Level, MAX_REGIONS};
use super::{GENERATOR_COUNT, GeneratorType, SoundFont};
use crate::Error;
use crate::error::{BuildError, BuildErrorKind};

/// The zero points written after each sample (§6.1).
const GUARD: usize = 46;

/// The most records a list indexed by 16 bits holds, its terminal record
/// not counted.
const MAX_INDEX: usize = 65535;

/// Text chunks in INFO hold 256 bytes at most, the comment 65536 (§5),
/// the terminating zero included.
const MAX_TEXT: usize = 256;
const MAX_COMMENT: usize = 65536;

/// A sample added to a [`SoundFontBuilder`], for the zones of its
/// instruments to play.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SampleId(usize);

/// An instrument added to a [`SoundFontBuilder`], for the zones of its
/// presets to play.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InstrumentId(usize);

/// How a zone plays its sample's loop (the sampleModes generator, §8.1.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum LoopMode {
    /// Once through, without looping: the default.
    #[default]
    Off = 0,
    /// Round the loop for as long as the note sounds, its release included.
    Continuous = 1,
    /// Round the loop until the note is released, then on to the end of
    /// the sample.
    UntilRelease = 3,
}

/// A mono sample to add to a [`SoundFontBuilder`]: its points, its sample
/// rate, the key it sounds at, and its loop if it has one.
///
/// Its [`Debug`](fmt::Debug) output gives the number of points, not the
/// points.
#[derive(Clone)]
pub struct SampleSpec {
    name: String,
    pcm: Vec<i16>,
    sample_rate: u32,
    original_pitch: u8,
    pitch_correction: i8,
    loop_points: Option<(u32, u32)>,
}

impl SampleSpec {
    /// A sample of 16-bit points at `sample_rate` Hz, sounding at key 60
    /// and not looped. Pass a `Vec<i16>` to have it taken without a copy.
    ///
    /// Names are cut to 20 bytes in the file.
    pub fn new(name: &str, pcm: impl Into<Vec<i16>>, sample_rate: u32) -> SampleSpec {
        SampleSpec {
            name: name.into(),
            pcm: pcm.into(),
            sample_rate,
            original_pitch: 60,
            pitch_correction: 0,
            loop_points: None,
        }
    }

    /// A sample of floating-point points, −1 to 1: values beyond are
    /// clamped, and NaN is taken as 0.
    pub fn from_f32(name: &str, pcm: &[f32], sample_rate: u32) -> SampleSpec {
        // `as` saturates and turns NaN into 0.
        let points = pcm.iter().map(|&x| (x.clamp(-1.0, 1.0) * 32767.0).round() as i16).collect::<Vec<i16>>();
        SampleSpec::new(name, points, sample_rate)
    }

    /// The MIDI key the recording sounds at, 0 to 127: playing that key
    /// plays the sample at its own speed.
    pub fn original_pitch(mut self, key: u8) -> Self {
        self.original_pitch = key;
        self
    }

    /// A correction of the pitch in cents, added when playing: negative
    /// for a recording that is sharp of its [key](Self::original_pitch).
    pub fn pitch_correction(mut self, cents: i8) -> Self {
        self.pitch_correction = cents;
        self
    }

    /// The loop: from point `start` up to, not including, point `end`,
    /// counted from the sample's first point. It must lie within the sample
    /// and have two points or more.
    ///
    /// A zone loops only if its [loop mode](ZoneSpec::loop_mode) says so;
    /// a sample without loop points plays once through whatever the mode.
    pub fn loop_points(mut self, start: u32, end: u32) -> Self {
        self.loop_points = Some((start, end));
        self
    }
}

impl fmt::Debug for SampleSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SampleSpec")
            .field("name", &self.name)
            .field("points", &self.pcm.len())
            .field("sample_rate", &self.sample_rate)
            .field("original_pitch", &self.original_pitch)
            .field("pitch_correction", &self.pitch_correction)
            .field("loop_points", &self.loop_points)
            .finish()
    }
}

/// A zone of an instrument or of a preset: the keys and velocities it
/// plays for, and its generators.
///
/// In an instrument zone a generator's value is the value itself; in a
/// preset zone it is added to the instrument's (§9.4). A global zone
/// ([`InstrumentSpec::global`], [`PresetSpec::global`]) gives the other
/// zones the generators they do not set themselves.
#[derive(Clone, Debug, Default)]
pub struct ZoneSpec {
    keys: Option<(u8, u8)>,
    velocities: Option<(u8, u8)>,
    generators: Vec<(GeneratorType, i16)>,
}

impl ZoneSpec {
    /// A zone for every key and velocity, setting no generators.
    pub fn new() -> ZoneSpec {
        ZoneSpec::default()
    }

    /// The keys the zone plays for, `low` to `high`, both included.
    pub fn key_range(mut self, low: u8, high: u8) -> Self {
        self.keys = Some((low, high));
        self
    }

    /// The velocities the zone plays for, `low` to `high`, both included.
    pub fn velocity_range(mut self, low: u8, high: u8) -> Self {
        self.velocities = Some((low, high));
        self
    }

    /// Sets a generator, in the units of the SoundFont specification (see
    /// [`GeneratorType`]). Of two values for one generator, the later
    /// counts. Values out of a generator's range are clamped when a note
    /// plays.
    ///
    /// Building fails for the generators a zone cannot set: the unused and
    /// reserved ones; in a preset zone, those only instruments have (the
    /// sample offsets, `SampleModes`, `ExclusiveClass`, `OverridingRootKey`,
    /// `Keynum`, `Velocity`); and `KeyRange`, `VelRange`, `Instrument` and
    /// `SampleId`, which [`key_range`](Self::key_range),
    /// [`velocity_range`](Self::velocity_range), [`PresetSpec::zone`] and
    /// [`InstrumentSpec::zone`] set.
    pub fn generator(mut self, generator: GeneratorType, value: i16) -> Self {
        self.generators.push((generator, value));
        self
    }

    /// Sets a generator that is a time (the delay, attack, hold, decay and
    /// release of the envelopes, the delay of the LFOs) to `seconds`,
    /// converted to the specification's timecents (1200 log2 of the
    /// seconds, kept within −12000 to 8000; 0 or less gives the shortest).
    ///
    /// For instrument zones: in a preset zone timecents are added to the
    /// instrument's, which multiplies the time.
    pub fn seconds(self, generator: GeneratorType, seconds: f32) -> Self {
        let timecents = if seconds.is_nan() || seconds <= 0.0 {
            -12000
        } else {
            (1200.0 * f64::from(seconds).log2()).round().clamp(-12000.0, 8000.0) as i16
        };
        self.generator(generator, timecents)
    }

    /// How the zone plays its sample's loop (`SampleModes`); instrument
    /// zones only.
    pub fn loop_mode(self, mode: LoopMode) -> Self {
        self.generator(GeneratorType::SampleModes, mode as i16)
    }

    /// The key the zone's sample sounds at, instead of the sample's
    /// [original pitch](SampleSpec::original_pitch) (`OverridingRootKey`);
    /// instrument zones only.
    pub fn root_key(self, key: u8) -> Self {
        self.generator(GeneratorType::OverridingRootKey, i16::from(key))
    }
}

/// An instrument to add to a [`SoundFontBuilder`]: zones playing samples.
#[derive(Clone, Debug)]
pub struct InstrumentSpec {
    name: String,
    global: Option<ZoneSpec>,
    zones: Vec<(SampleId, ZoneSpec)>,
}

impl InstrumentSpec {
    /// An instrument without zones yet; it needs one at least. Names are
    /// cut to 20 bytes in the file.
    pub fn new(name: &str) -> InstrumentSpec {
        InstrumentSpec { name: name.into(), global: None, zones: Vec::new() }
    }

    /// The global zone: its generators count in every zone that does not
    /// set them itself, and its ranges narrow theirs.
    pub fn global(mut self, zone: ZoneSpec) -> Self {
        self.global = Some(zone);
        self
    }

    /// Adds a zone playing `sample`. A note plays every zone whose ranges
    /// contain its key and velocity.
    pub fn zone(mut self, sample: SampleId, zone: ZoneSpec) -> Self {
        self.zones.push((sample, zone));
        self
    }
}

/// A preset to add to a [`SoundFontBuilder`]: what a bank and program
/// play, as zones playing instruments.
#[derive(Clone, Debug)]
pub struct PresetSpec {
    name: String,
    bank: u16,
    program: u8,
    global: Option<ZoneSpec>,
    zones: Vec<(InstrumentId, ZoneSpec)>,
}

impl PresetSpec {
    /// A preset without zones yet; it needs one at least. `bank` is the
    /// MIDI bank (128 for drum kits), `program` the MIDI program, 0 to 127.
    /// Names are cut to 20 bytes in the file.
    pub fn new(name: &str, bank: u16, program: u8) -> PresetSpec {
        PresetSpec { name: name.into(), bank, program, global: None, zones: Vec::new() }
    }

    /// The global zone: its generators count in every zone that does not
    /// set them itself, and its ranges narrow theirs.
    pub fn global(mut self, zone: ZoneSpec) -> Self {
        self.global = Some(zone);
        self
    }

    /// Adds a zone playing `instrument`; `ZoneSpec::new()` plays it as it
    /// is. The zone's generators are added to the instrument's.
    pub fn zone(mut self, instrument: InstrumentId, zone: ZoneSpec) -> Self {
        self.zones.push((instrument, zone));
        self
    }
}

/// Builds a [`SoundFont`] in memory from PCM audio, without a file: add
/// samples, instruments whose zones play the samples, and presets whose
/// zones play the instruments, then [`build`](Self::build).
///
/// ```
/// use std::sync::Arc;
/// use nerdsynth::soundfont::{GeneratorType as G, InstrumentSpec, LoopMode, PresetSpec, SampleSpec, ZoneSpec};
/// use nerdsynth::{Config, Event, SoundFontBuilder, Synth};
///
/// # fn main() -> Result<(), nerdsynth::Error> {
/// // Two recordings, at 48 kHz: one of C4 as 16-bit points, one of G4 as floats.
/// # let (do_pcm, sol_pcm) = (vec![0i16; 48000], vec![0.0f32; 48000]);
/// let mut builder = SoundFontBuilder::new();
/// builder.name("My voice");
/// let c4 = builder.add_sample(
///     // 12 cents sharp of key 60; looped over its steady part.
///     SampleSpec::new("do", do_pcm, 48000).original_pitch(60).pitch_correction(-12).loop_points(12000, 40000),
/// );
/// let g4 = builder.add_sample(SampleSpec::from_f32("sol", &sol_pcm, 48000).original_pitch(67).loop_points(9000, 41000));
/// let voice = builder.add_instrument(
///     InstrumentSpec::new("voice")
///         // For both zones: held notes go round the loop, under a volume envelope.
///         .global(
///             ZoneSpec::new()
///                 .loop_mode(LoopMode::Continuous)
///                 .seconds(G::AttackVolEnv, 0.02)
///                 .seconds(G::DecayVolEnv, 0.3)
///                 .generator(G::SustainVolEnv, 60) // centibels below the peak
///                 .seconds(G::ReleaseVolEnv, 0.25),
///         )
///         // Each key plays the nearer recording, repitched.
///         .zone(c4, ZoneSpec::new().key_range(0, 63))
///         .zone(g4, ZoneSpec::new().key_range(64, 127)),
/// );
/// builder.add_preset(PresetSpec::new("Voice 1", 0, 5).zone(voice, ZoneSpec::new()));
/// let sound_font = Arc::new(builder.build()?);
///
/// let mut synth = Synth::new(sound_font, Config::new(48000))?;
/// synth.send(Event::ProgramChange { channel: 2, program: 5 });
/// synth.send(Event::NoteOn { channel: 2, key: 62, velocity: 100 });
/// # Ok(())
/// # }
/// ```
///
/// Everything is checked when building, and a mistake is an
/// [`Error::Build`] telling its [kind](BuildError::kind), never a panic.
/// [`to_bytes`](Self::to_bytes) and [`write`](Self::write) give the same
/// SoundFont as a SoundFont 2 file. Building leaves the builder as it is:
/// more can be added and built again.
///
/// Building allocates and takes time in proportion to the sample data
/// (which is in memory about three times at its peak): do it off the audio
/// thread.
///
/// Samples are mono and 16-bit, and zones have no modulators but the
/// default ones.
///
/// Its [`Debug`](fmt::Debug) output is a summary, not the data.
#[derive(Clone)]
pub struct SoundFontBuilder {
    name: String,
    author: Option<String>,
    copyright: Option<String>,
    comment: Option<String>,
    product: Option<String>,
    creation_date: Option<String>,
    software: Option<String>,
    samples: Vec<SampleSpec>,
    instruments: Vec<InstrumentSpec>,
    presets: Vec<PresetSpec>,
}

impl Default for SoundFontBuilder {
    fn default() -> Self {
        SoundFontBuilder::new()
    }
}

impl SoundFontBuilder {
    /// An empty builder: a SoundFont named "Untitled", made with
    /// "NerdSynth".
    pub fn new() -> SoundFontBuilder {
        SoundFontBuilder {
            name: "Untitled".into(),
            author: None,
            copyright: None,
            comment: None,
            product: None,
            creation_date: None,
            software: Some("NerdSynth".into()),
            samples: Vec::new(),
            instruments: Vec::new(),
            presets: Vec::new(),
        }
    }

    /// The SoundFont's name (INAM). Like the other texts but the comment,
    /// it is cut to 255 bytes in the file.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.into();
        self
    }

    /// Who made the sounds (IENG).
    pub fn author(&mut self, author: &str) -> &mut Self {
        self.author = Some(author.into());
        self
    }

    /// The copyright notice (ICOP).
    pub fn copyright(&mut self, copyright: &str) -> &mut Self {
        self.copyright = Some(copyright.into());
        self
    }

    /// Comments (ICMT), cut to 65535 bytes in the file.
    pub fn comment(&mut self, comment: &str) -> &mut Self {
        self.comment = Some(comment.into());
        self
    }

    /// The product the SoundFont is made for (IPRD).
    pub fn product(&mut self, product: &str) -> &mut Self {
        self.product = Some(product.into());
        self
    }

    /// When it was made (ICRD), as any text; the specification suggests
    /// the form "April 3, 2026".
    pub fn creation_date(&mut self, date: &str) -> &mut Self {
        self.creation_date = Some(date.into());
        self
    }

    /// The tool it is made with (ISFT), instead of "NerdSynth".
    pub fn software(&mut self, software: &str) -> &mut Self {
        self.software = Some(software.into());
        self
    }

    /// Adds a sample, for instrument zones to play. A [`SampleId`] counts
    /// only in the builder that gave it.
    pub fn add_sample(&mut self, sample: SampleSpec) -> SampleId {
        self.samples.push(sample);
        SampleId(self.samples.len() - 1)
    }

    /// Adds an instrument, for preset zones to play. An [`InstrumentId`]
    /// counts only in the builder that gave it.
    pub fn add_instrument(&mut self, instrument: InstrumentSpec) -> InstrumentId {
        self.instruments.push(instrument);
        InstrumentId(self.instruments.len() - 1)
    }

    /// Adds a preset: what its bank and program play. Each bank and
    /// program can have one preset.
    pub fn add_preset(&mut self, preset: PresetSpec) -> &mut Self {
        self.presets.push(preset);
        self
    }

    /// Builds the SoundFont, checking everything.
    ///
    /// Allocates, and takes time in proportion to the sample data: call it
    /// off the audio thread.
    ///
    /// # Errors
    ///
    /// [`Error::Build`] when what was added makes no valid SoundFont; see
    /// [`BuildErrorKind`].
    pub fn build(&self) -> Result<SoundFont, Error> {
        // The reader finding fault with a file the checks let through
        // would be a bug here; its error is passed on all the same.
        SoundFont::from_bytes(&self.to_bytes()?)
    }

    /// The SoundFont as a SoundFont 2 file (version 2.01) in memory;
    /// [`SoundFont::from_bytes`] of it gives what [`build`](Self::build)
    /// gives.
    ///
    /// # Errors
    ///
    /// As [`build`](Self::build).
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let encoded = self.encode()?;
        // Checked to be under 4 GiB, and about the size of the samples the
        // builder holds already.
        let mut out = Vec::with_capacity(encoded.riff_size() as usize + 8);
        self.emit(&encoded, &mut out)?;
        Ok(out)
    }

    /// Writes the SoundFont as a SoundFont 2 file. Nothing is written
    /// when the checks fail. The writes are many and small: give it a
    /// buffered writer.
    ///
    /// # Errors
    ///
    /// As [`build`](Self::build), and [`Error::Io`] when writing fails.
    pub fn write<W: Write>(&self, mut writer: W) -> Result<(), Error> {
        let encoded = self.encode()?;
        self.emit(&encoded, &mut writer)?;
        Ok(())
    }

    /// Checks everything and lays out all of the file but the sample data.
    fn encode(&self) -> Result<Encoded, BuildError> {
        let shdr = self.sample_headers()?;
        let inst = self.instrument_lists()?;
        let phdr = self.preset_lists()?;

        let mut pdta = Vec::new();
        for (id, data) in [
            (b"phdr", &phdr.headers),
            (b"pbag", &phdr.bags),
            (b"pmod", &phdr.modulators),
            (b"pgen", &phdr.generators),
            (b"inst", &inst.headers),
            (b"ibag", &inst.bags),
            (b"imod", &inst.modulators),
            (b"igen", &inst.generators),
            (b"shdr", &shdr),
        ] {
            chunk(&mut pdta, id, data);
        }

        let mut info = Vec::new();
        chunk(&mut info, b"ifil", &[2, 0, 1, 0]);
        chunk(&mut info, b"isng", &zero_terminated("EMU8000", MAX_TEXT));
        chunk(&mut info, b"INAM", &zero_terminated(&self.name, MAX_TEXT));
        for (id, text, max) in [
            (b"ICRD", &self.creation_date, MAX_TEXT),
            (b"IENG", &self.author, MAX_TEXT),
            (b"IPRD", &self.product, MAX_TEXT),
            (b"ICOP", &self.copyright, MAX_TEXT),
            (b"ICMT", &self.comment, MAX_COMMENT),
            (b"ISFT", &self.software, MAX_TEXT),
        ] {
            if let Some(text) = text {
                chunk(&mut info, id, &zero_terminated(text, max));
            }
        }

        let points = self.samples.iter().map(|s| (s.pcm.len() + GUARD) as u64).sum();
        let encoded = Encoded { info, pdta, points };
        if encoded.riff_size() > u64::from(u32::MAX) {
            return Err(BuildError::new(BuildErrorKind::TooLarge, "the file would be larger than 4 GiB"));
        }
        Ok(encoded)
    }

    /// Checks the samples and gives the shdr chunk.
    fn sample_headers(&self) -> Result<Vec<u8>, BuildError> {
        too_many(self.samples.len(), "samples")?;
        let mut shdr = Vec::with_capacity((self.samples.len() + 1) * 46);
        // In points; the whole is checked against 4 GiB afterwards, and the
        // header is not used if that fails.
        let mut start = 0u64;
        for (i, s) in self.samples.iter().enumerate() {
            let fail = |kind, what: String| Err(BuildError::new(kind, format!("sample {i} ({:?}) {what}", s.name)));
            let len = s.pcm.len() as u64;
            if len < 2 {
                return fail(BuildErrorKind::SampleTooShort, format!("has {len} points; it needs 2 at least"));
            }
            if s.sample_rate == 0 {
                return fail(BuildErrorKind::SampleRate, "has a sample rate of 0".into());
            }
            if s.original_pitch > 127 {
                return fail(BuildErrorKind::OriginalPitch, format!("has the original pitch {}", s.original_pitch));
            }
            let (loop_start, loop_end) = s.loop_points.unwrap_or((0, 0));
            if s.loop_points.is_some() {
                let (ls, le) = (u64::from(loop_start), u64::from(loop_end));
                if ls + 2 > le || le > len {
                    return fail(
                        BuildErrorKind::LoopPoints,
                        format!("has a loop of {loop_start} to {loop_end} in {len} points"),
                    );
                }
            }
            shdr.extend_from_slice(&name20(&s.name));
            for position in [start, start + len, start + u64::from(loop_start), start + u64::from(loop_end)] {
                shdr.extend_from_slice(&(position as u32).to_le_bytes());
            }
            shdr.extend_from_slice(&s.sample_rate.to_le_bytes());
            shdr.push(s.original_pitch);
            shdr.push(s.pitch_correction as u8);
            // No linked sample; a mono sample.
            shdr.extend_from_slice(&[0, 0, 1, 0]);
            start += len + GUARD as u64;
        }
        shdr.extend_from_slice(&name20("EOS"));
        shdr.extend_from_slice(&[0; 26]);
        Ok(shdr)
    }

    /// Checks the instruments and gives their chunks.
    fn instrument_lists(&self) -> Result<Lists, BuildError> {
        too_many(self.instruments.len(), "instruments")?;
        let mut lists = Lists::new(Level::Instrument);
        for (i, spec) in self.instruments.iter().enumerate() {
            let owner = || format!("instrument {i} ({:?})", spec.name);
            if spec.zones.is_empty() {
                return Err(BuildError::new(BuildErrorKind::NoZones, format!("{} has no zones", owner())));
            }
            lists.headers.extend_from_slice(&name20(&spec.name));
            lists.headers.extend_from_slice(&lists.bag_index()?);
            if let Some(global) = &spec.global {
                lists.zone(global, None, &|| format!("the global zone of {}", owner()))?;
            }
            for (j, (sample, zone)) in spec.zones.iter().enumerate() {
                let place = || format!("zone {j} of {}", owner());
                if sample.0 >= self.samples.len() {
                    return Err(BuildError::new(
                        BuildErrorKind::UnknownSample,
                        format!("{} plays a sample that is not this builder's", place()),
                    ));
                }
                lists.zone(zone, Some(sample.0 as u16), &place)?;
            }
        }
        lists.headers.extend_from_slice(&name20("EOI"));
        lists.finish()?;
        Ok(lists)
    }

    /// Checks the presets and gives their chunks.
    fn preset_lists(&self) -> Result<Lists, BuildError> {
        let mut lists = Lists::new(Level::Preset);
        let mut programs = HashSet::new();
        let mut regions = 0usize;
        for (i, spec) in self.presets.iter().enumerate() {
            let owner = || format!("preset {i} ({:?})", spec.name);
            if spec.zones.is_empty() {
                return Err(BuildError::new(BuildErrorKind::NoZones, format!("{} has no zones", owner())));
            }
            if spec.program > 127 {
                return Err(BuildError::new(
                    BuildErrorKind::Program,
                    format!("{} has the program {}", owner(), spec.program),
                ));
            }
            if !programs.insert((spec.bank, spec.program)) {
                return Err(BuildError::new(
                    BuildErrorKind::DuplicatePreset,
                    format!("{} is a second preset of bank {} and program {}", owner(), spec.bank, spec.program),
                ));
            }
            lists.headers.extend_from_slice(&name20(&spec.name));
            lists.headers.extend_from_slice(&u16::from(spec.program).to_le_bytes());
            lists.headers.extend_from_slice(&spec.bank.to_le_bytes());
            lists.headers.extend_from_slice(&lists.bag_index()?);
            // The library, genre and morphology, unused (§7.2).
            lists.headers.extend_from_slice(&[0; 12]);
            if let Some(global) = &spec.global {
                lists.zone(global, None, &|| format!("the global zone of {}", owner()))?;
            }
            for (j, (instrument, zone)) in spec.zones.iter().enumerate() {
                let place = || format!("zone {j} of {}", owner());
                let Some(target) = self.instruments.get(instrument.0) else {
                    return Err(BuildError::new(
                        BuildErrorKind::UnknownInstrument,
                        format!("{} plays an instrument that is not this builder's", place()),
                    ));
                };
                regions += target.zones.len();
                if regions > MAX_REGIONS {
                    return Err(BuildError::new(
                        BuildErrorKind::TooLarge,
                        format!("more than {MAX_REGIONS} regions (pairs of a preset zone and an instrument zone)"),
                    ));
                }
                lists.zone(zone, Some(instrument.0 as u16), &place)?;
            }
        }
        lists.headers.extend_from_slice(&name20("EOP"));
        lists.headers.extend_from_slice(&[0; 4]);
        lists.finish()?;
        lists.headers.extend_from_slice(&[0; 12]);
        Ok(lists)
    }

    /// Writes the file: what [`encode`](Self::encode) laid out, around the
    /// sample data.
    fn emit<W: Write>(&self, e: &Encoded, w: &mut W) -> io::Result<()> {
        let list = |w: &mut W, kind: &[u8; 4], size: u64| -> io::Result<()> {
            w.write_all(b"LIST")?;
            w.write_all(&(size as u32 + 4).to_le_bytes())?;
            w.write_all(kind)
        };
        w.write_all(b"RIFF")?;
        w.write_all(&(e.riff_size() as u32).to_le_bytes())?;
        w.write_all(b"sfbk")?;

        list(w, b"INFO", e.info.len() as u64)?;
        w.write_all(&e.info)?;

        list(w, b"sdta", 8 + 2 * e.points)?;
        w.write_all(b"smpl")?;
        w.write_all(&((2 * e.points) as u32).to_le_bytes())?;
        let mut block = Vec::with_capacity(1 << 16);
        for s in &self.samples {
            for points in s.pcm.chunks(1 << 15) {
                block.clear();
                block.extend(points.iter().flat_map(|p| p.to_le_bytes()));
                w.write_all(&block)?;
            }
            w.write_all(&[0; 2 * GUARD])?;
        }

        list(w, b"pdta", e.pdta.len() as u64)?;
        w.write_all(&e.pdta)
    }
}

impl fmt::Debug for SoundFontBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SoundFontBuilder")
            .field("name", &self.name)
            .field("presets", &self.presets.len())
            .field("instruments", &self.instruments.len())
            .field("samples", &self.samples.len())
            .field("sample_points", &self.samples.iter().map(|s| s.pcm.len()).sum::<usize>())
            .finish()
    }
}

/// All of a file but its sample data, checked.
struct Encoded {
    /// The INFO list's chunks.
    info: Vec<u8>,
    /// The pdta list's chunks.
    pdta: Vec<u8>,
    /// The sample points, each sample's guard points included.
    points: u64,
}

impl Encoded {
    /// The size of the RIFF chunk's data: its form and its three lists.
    fn riff_size(&self) -> u64 {
        4 + (12 + self.info.len() as u64) + (12 + 8 + 2 * self.points) + (12 + self.pdta.len() as u64)
    }
}

/// The header, zone, modulator and generator chunks of the presets or of
/// the instruments, as they grow.
struct Lists {
    level: Level,
    headers: Vec<u8>,
    bags: Vec<u8>,
    modulators: Vec<u8>,
    generators: Vec<u8>,
    bag_count: usize,
    generator_count: usize,
}

impl Lists {
    fn new(level: Level) -> Lists {
        Lists {
            level,
            headers: Vec::new(),
            bags: Vec::new(),
            // No modulators but the terminal record.
            modulators: vec![0; 10],
            generators: Vec::new(),
            bag_count: 0,
            generator_count: 0,
        }
    }

    /// The index of the next zone, for a header.
    fn bag_index(&self) -> Result<[u8; 2], BuildError> {
        too_many(self.bag_count, &format!("{} zones", self.level.name()))?;
        Ok((self.bag_count as u16).to_le_bytes())
    }

    /// Checks a zone and adds it; `link` is the sample or instrument it
    /// plays, none for a global zone. `place` says where it is, for errors.
    fn zone(&mut self, zone: &ZoneSpec, link: Option<u16>, place: &dyn Fn() -> String) -> Result<(), BuildError> {
        let fail = |kind, what: String| BuildError::new(kind, format!("{}: {what}", place()));
        for (range, kind, what) in
            [(zone.keys, BuildErrorKind::KeyRange, "key"), (zone.velocities, BuildErrorKind::VelocityRange, "velocity")]
        {
            if let Some((low, high)) = range {
                if low > high || high > 127 {
                    return Err(fail(kind, format!("a {what} range of {low} to {high}")));
                }
            }
        }
        let mut values = [None; GENERATOR_COUNT];
        for &(generator, value) in &zone.generators {
            let number = generator as u16;
            // The ranges and the link have their own methods, and their
            // places in the list.
            if matches!(number, 41 | 43 | 44 | 53) || !self.level.allows(number) {
                return Err(fail(
                    BuildErrorKind::Generator,
                    format!("a {} zone cannot set the generator {generator:?}", self.level.name()),
                ));
            }
            values[usize::from(number)] = Some(value);
        }

        // The zone starts at the generators so far; the index is checked
        // to fit when the next zone or the terminal record takes it.
        too_many(self.bag_count, &format!("{} zones", self.level.name()))?;
        too_many(self.generator_count, &format!("{} generators", self.level.name()))?;
        self.bags.extend_from_slice(&(self.generator_count as u16).to_le_bytes());
        self.bags.extend_from_slice(&[0, 0]);
        self.bag_count += 1;

        // §8.1.2: the key range first, then the velocity range; the sample
        // or instrument last.
        let range =
            |number: u16, range: Option<(u8, u8)>| range.map(|(low, high)| (number, u16::from_le_bytes([low, high])));
        let link = link.map(|index| (if self.level == Level::Preset { 41 } else { 53 }, index));
        let set = values.iter().enumerate().filter_map(|(number, value)| value.map(|v| (number as u16, v as u16)));
        for (number, amount) in
            range(43, zone.keys).into_iter().chain(range(44, zone.velocities)).chain(set).chain(link)
        {
            self.generators.extend_from_slice(&number.to_le_bytes());
            self.generators.extend_from_slice(&amount.to_le_bytes());
            self.generator_count += 1;
        }
        Ok(())
    }

    /// Adds the terminal records of the zones and the generators, and the
    /// terminal header's zone index.
    fn finish(&mut self) -> Result<(), BuildError> {
        too_many(self.generator_count, &format!("{} generators", self.level.name()))?;
        let bag = self.bag_index()?;
        self.headers.extend_from_slice(&bag);
        self.bags.extend_from_slice(&(self.generator_count as u16).to_le_bytes());
        self.bags.extend_from_slice(&[0, 0]);
        self.generators.extend_from_slice(&[0; 4]);
        Ok(())
    }
}

/// Fails when a list has more items than 16 bits index.
fn too_many(count: usize, what: &str) -> Result<(), BuildError> {
    if count > MAX_INDEX {
        return Err(BuildError::new(BuildErrorKind::TooLarge, format!("more than {MAX_INDEX} {what}")));
    }
    Ok(())
}

/// The text up to its first zero character, cut to `max` bytes at most
/// without splitting a character.
fn cut(text: &str, max: usize) -> &str {
    let text = text.split('\0').next().unwrap_or_default();
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A name as the header lists store it: 20 bytes, filled up with zeros.
fn name20(name: &str) -> [u8; 20] {
    let mut out = [0; 20];
    let name = cut(name, 20);
    out[..name.len()].copy_from_slice(name.as_bytes());
    out
}

/// A text as INFO stores it: ended by a zero, of an even length, `max`
/// bytes at most.
fn zero_terminated(text: &str, max: usize) -> Vec<u8> {
    let mut out = cut(text, max - 1).as_bytes().to_vec();
    out.push(0);
    if out.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// Appends a chunk of an even size.
fn chunk(out: &mut Vec<u8>, id: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

#[cfg(test)]
mod tests;
