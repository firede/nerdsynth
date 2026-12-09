//! Playing what a `SoundFontBuilder` builds (B-SF-02 to B-SF-05), and
//! random input to it (B-SF-01), through the public interface only.

use std::sync::Arc;

use nerdsynth::error::BuildErrorKind;
use nerdsynth::soundfont::{
    GeneratorType as G, InstrumentSpec, LoopMode, ModList, PresetSpec, SampleId, SampleSpec, ZoneSpec,
};
use nerdsynth::{Config, Error, Event, SoundFont, SoundFontBuilder, Synth};

const SR: u32 = 44100;

/// A sine of `period` points a cycle, `len` points long, as floats.
fn sine(len: usize, period: f64) -> Vec<f32> {
    (0..len).map(|i| ((i as f64 / period * std::f64::consts::TAU).sin() * 0.6) as f32).collect()
}

fn synth(sf: &Arc<SoundFont>) -> Synth {
    let mut config = Config::new(SR);
    config.effects = false;
    Synth::new(sf.clone(), config).unwrap()
}

fn render(s: &mut Synth, frames: usize) -> Vec<f32> {
    let (mut l, mut r) = (vec![0.0; frames], vec![0.0; frames]);
    assert_eq!(s.render(&mut l, &mut r), frames);
    l
}

fn on(channel: u8, key: u8) -> Event {
    Event::NoteOn { channel, key, velocity: 100 }
}

/// The frequency of a signal by its upward zero crossings, interpolated.
fn frequency(x: &[f32]) -> f64 {
    let crossings: Vec<f64> = (1..x.len())
        .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
        .map(|i| (i - 1) as f64 + f64::from(x[i - 1] / (x[i - 1] - x[i])))
        .collect();
    assert!(crossings.len() > 10, "{} crossings", crossings.len());
    (crossings.len() - 1) as f64 / (crossings[crossings.len() - 1] - crossings[0]) * f64::from(SR)
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

/// Whether `f` is within a cent of `expected`.
#[track_caller]
fn assert_pitch(f: f64, expected: f64) {
    let cents = 1200.0 * (f / expected).log2();
    assert!(cents.abs() < 1.0, "{f} Hz, not {expected} Hz: {cents} cents off");
}

/// One preset (0:0) of one looped sine at `sample_rate`, `period` points a
/// cycle, changed by `spec` first.
fn one_sine(sample_rate: u32, period: usize, spec: impl FnOnce(SampleSpec) -> SampleSpec) -> Arc<SoundFont> {
    let mut b = SoundFontBuilder::new();
    let len = period * 200;
    let sample = SampleSpec::from_f32("sine", &sine(len, period as f64), sample_rate);
    let s = b.add_sample(spec(sample.loop_points(period as u32 * 10, period as u32 * 190)));
    let i = b.add_instrument(InstrumentSpec::new("sine").zone(s, ZoneSpec::new().loop_mode(LoopMode::Continuous)));
    b.add_preset(PresetSpec::new("sine", 0, 0).zone(i, ZoneSpec::new()));
    Arc::new(b.build().unwrap())
}

/// The frequency key `key` plays at, measured over a second.
fn played(sf: &Arc<SoundFont>, key: u8) -> f64 {
    let mut s = synth(sf);
    s.send(on(0, key));
    frequency(&render(&mut s, SR as usize)[2000..])
}

/// B-SF-03: a sample of a known pitch plays every key at its pitch, by its
/// original pitch, its correction and its sample rate.
#[test]
fn keys_play_at_their_pitch() {
    // 100 points a cycle at 44100 Hz: 441 Hz, recorded as key 69.
    let sf = one_sine(SR, 100, |s| s.original_pitch(69));
    for key in [45, 57, 62, 69, 70, 76, 81, 93] {
        assert_pitch(played(&sf, key), 441.0 * 2f64.powf((f64::from(key) - 69.0) / 12.0));
    }
    // The default original pitch is 60.
    assert_pitch(played(&one_sine(SR, 100, |s| s), 60), 441.0);
    assert_pitch(played(&one_sine(SR, 100, |s| s), 72), 882.0);

    // 441 Hz is 3.93 cents sharp of key 69: a correction of -4 puts it
    // within a tenth of a cent of 440 Hz.
    let corrected = played(&one_sine(SR, 100, |s| s.original_pitch(69).pitch_correction(-4)), 69);
    assert_pitch(corrected, 441.0 * 2f64.powf(-4.0 / 1200.0));
    assert!((1200.0 * (corrected / 440.0).log2()).abs() < 0.2, "{corrected}");
    assert_pitch(
        played(&one_sine(SR, 100, |s| s.original_pitch(69).pitch_correction(50)), 69),
        441.0 * 2f64.powf(50.0 / 1200.0),
    );

    // The same points at other sample rates are other pitches, and play
    // at them on a synthesizer of 44100 Hz.
    assert_pitch(played(&one_sine(22050, 100, |s| s.original_pitch(57)), 57), 220.5);
    assert_pitch(played(&one_sine(48000, 100, |s| s.original_pitch(71)), 71), 480.0);
    assert_pitch(played(&one_sine(48000, 100, |s| s.original_pitch(71)), 59), 240.0);
}

/// B-SF-04: a held note of a looped sample sounds on past the sample's
/// length; an unlooped sample ends, whatever the loop mode.
#[test]
fn a_looped_sample_sustains_and_an_unlooped_one_ends() {
    let mut b = SoundFontBuilder::new();
    // A tenth of a second each.
    let pcm = sine(4410, 100.0);
    let looped = b.add_sample(SampleSpec::from_f32("looped", &pcm, SR).loop_points(1000, 4000));
    let unlooped = b.add_sample(SampleSpec::from_f32("unlooped", &pcm, SR));
    let programs = [
        (looped, LoopMode::Continuous),
        (looped, LoopMode::Off),
        (unlooped, LoopMode::Continuous),
        (unlooped, LoopMode::Off),
        (looped, LoopMode::UntilRelease),
    ];
    for (program, (sample, mode)) in programs.into_iter().enumerate() {
        let zone = ZoneSpec::new().loop_mode(mode).seconds(G::ReleaseVolEnv, 2.0);
        let i = b.add_instrument(InstrumentSpec::new("i").zone(sample, zone));
        b.add_preset(PresetSpec::new("p", 0, program as u8).zone(i, ZoneSpec::new()));
    }
    let sf = Arc::new(b.build().unwrap());

    // The level of the first 50 ms, and of 50 ms after 2 s, of a held note.
    let levels = |program: u8| {
        let mut s = synth(&sf);
        s.send(Event::ProgramChange { channel: 0, program });
        s.send(on(0, 60));
        let out = render(&mut s, 2 * SR as usize + 2205);
        (rms(&out[..2205]), rms(&out[2 * SR as usize..]), s.active_voices())
    };
    let (start, later, voices) = levels(0);
    assert!(start > 0.05 && (later / start - 1.0).abs() < 0.05 && voices == 1, "{start} {later} {voices}");
    for program in [1, 2, 3] {
        let (start, later, voices) = levels(program);
        assert!(start > 0.05 && later == 0.0 && voices == 0, "program {program}: {start} {later} {voices}");
    }

    // The loop is the right points: the pitch holds after many rounds.
    let mut s = synth(&sf);
    s.send(on(0, 60));
    assert_pitch(frequency(&render(&mut s, 3 * SR as usize)[2 * SR as usize..]), 441.0);

    // Until release: it sustains while held, then leaves the loop and ends
    // with the sample, long before its release of 2 s is over.
    let mut s = synth(&sf);
    s.send(Event::ProgramChange { channel: 0, program: 4 });
    s.send(on(0, 60));
    let held = render(&mut s, SR as usize);
    assert!(rms(&held[SR as usize - 2205..]) > 0.05);
    s.send(Event::NoteOff { channel: 0, key: 60 });
    let released = render(&mut s, SR as usize / 2);
    assert!(rms(&released[..441]) > 0.03 && rms(&released[SR as usize / 4..]) == 0.0);
    assert_eq!(s.active_voices(), 0);
}

/// Six voices: presets on programs 0 to 5, each of its own sine; and the
/// first voice's sample.
fn voices() -> (SoundFontBuilder, SampleId) {
    let mut b = SoundFontBuilder::new();
    b.name("Voices").author("A singer").comment("Six voices");
    let mut first = None;
    for (program, period) in [100usize, 90, 80, 70, 60, 50].into_iter().enumerate() {
        let pcm = sine(period * 100, period as f64);
        let s = b.add_sample(
            SampleSpec::from_f32(&format!("sine {period}"), &pcm, SR).loop_points(0, (period * 100) as u32),
        );
        let i = b.add_instrument(
            InstrumentSpec::new(&format!("voice {program}")).zone(s, ZoneSpec::new().loop_mode(LoopMode::Continuous)),
        );
        b.add_preset(PresetSpec::new(&format!("Voice {program}"), 0, program as u8).zone(i, ZoneSpec::new()));
        first.get_or_insert(s);
    }
    (b, first.unwrap())
}

/// B-SF-05: each preset is found by its bank and program and plays its own
/// sound, on its own channel at the same time as the others.
#[test]
fn presets_are_selected_by_program() {
    let sf = Arc::new(voices().0.build().unwrap());
    assert_eq!(sf.presets().len(), 6);
    let play = |program: u8| {
        let mut s = synth(&sf);
        s.send(Event::ProgramChange { channel: 3, program });
        s.send(on(3, 60));
        render(&mut s, SR as usize / 2)
    };
    let outputs: Vec<Vec<f32>> = (0..6).map(play).collect();
    for (program, period) in [100.0, 90.0, 80.0, 70.0, 60.0, 50.0].into_iter().enumerate() {
        assert_eq!(sf.find_preset(0, program as u8), Some(program));
        assert_pitch(frequency(&outputs[program][2000..]), f64::from(SR) / period);
        for other in 0..program {
            assert_ne!(outputs[program], outputs[other]);
        }
    }

    // All six at once, a channel each: the sum of the six alone.
    let mut s = synth(&sf);
    for program in 0..6 {
        s.send(Event::ProgramChange { channel: program, program });
        s.send(on(program, 60));
    }
    assert_eq!(s.active_voices(), 6);
    let together = render(&mut s, SR as usize / 2);
    let mut each = synth(&sf);
    let mut sum = vec![0.0f32; together.len()];
    for program in 0..6 {
        each.reset();
        each.send(Event::ProgramChange { channel: program, program });
        each.send(on(program, 60));
        for (total, x) in sum.iter_mut().zip(render(&mut each, together.len())) {
            *total += x;
        }
    }
    let difference: Vec<f32> = together.iter().zip(&sum).map(|(a, b)| a - b).collect();
    assert!(rms(&difference) < 1e-4 * rms(&together), "{} of {}", rms(&difference), rms(&together));
}

/// B-SF-05: key ranges choose the sample, which is repitched for the keys
/// around its own; velocity ranges choose too.
#[test]
fn zones_split_the_keyboard() {
    let mut b = SoundFontBuilder::new();
    // Recordings of key 60 (100 points a cycle) and of key 67 (70 points).
    let low =
        b.add_sample(SampleSpec::from_f32("low", &sine(10000, 100.0), SR).original_pitch(60).loop_points(0, 10000));
    let high =
        b.add_sample(SampleSpec::from_f32("high", &sine(7000, 70.0), SR).original_pitch(67).loop_points(0, 7000));
    let i = b.add_instrument(
        InstrumentSpec::new("split")
            .global(ZoneSpec::new().loop_mode(LoopMode::Continuous))
            .zone(low, ZoneSpec::new().key_range(0, 63).velocity_range(0, 110))
            .zone(high, ZoneSpec::new().key_range(64, 127).velocity_range(0, 110))
            // Loud notes play the high recording an octave down instead.
            .zone(high, ZoneSpec::new().velocity_range(111, 127).root_key(79)),
    );
    b.add_preset(PresetSpec::new("split", 0, 0).zone(i, ZoneSpec::new()));
    let sf = Arc::new(b.build().unwrap());

    let play = |key: u8, velocity: u8| {
        let mut s = synth(&sf);
        s.send(Event::NoteOn { channel: 0, key, velocity });
        assert_eq!(s.active_voices(), 1);
        frequency(&render(&mut s, SR as usize / 2)[2000..])
    };
    let semitones = |n: f64| 2f64.powf(n / 12.0);
    assert_pitch(play(60, 100), 441.0);
    assert_pitch(play(63, 100), 441.0 * semitones(3.0));
    assert_pitch(play(48, 100), 441.0 * semitones(-12.0));
    assert_pitch(play(67, 100), 630.0);
    assert_pitch(play(64, 100), 630.0 * semitones(-3.0));
    assert_pitch(play(72, 100), 630.0 * semitones(5.0));
    assert_pitch(play(67, 120), 315.0);
}

/// B-SF-05: a global zone's volume envelope shapes every zone, a zone's
/// own generators count over it, and a preset zone's are added.
#[test]
fn global_zones_and_envelopes_apply() {
    let mut b = SoundFontBuilder::new();
    let s = b.add_sample(SampleSpec::new("dc", vec![16384i16; 2000], SR).loop_points(100, 1900));
    let envelope = ZoneSpec::new()
        .loop_mode(LoopMode::Continuous)
        .seconds(G::AttackVolEnv, 0.1)
        .seconds(G::HoldVolEnv, 0.1)
        .seconds(G::DecayVolEnv, 0.2)
        .generator(G::SustainVolEnv, 200)
        .seconds(G::ReleaseVolEnv, 0.1);
    let i = b.add_instrument(
        InstrumentSpec::new("enveloped")
            .global(envelope)
            .zone(s, ZoneSpec::new().key_range(0, 63))
            // A sustain of its own: none.
            .zone(s, ZoneSpec::new().key_range(64, 127).generator(G::SustainVolEnv, 0)),
    );
    b.add_preset(PresetSpec::new("as it is", 0, 0).zone(i, ZoneSpec::new()));
    // 10 dB quieter (the attenuation generator counts for 0.4 of its value).
    b.add_preset(PresetSpec::new("quiet", 0, 1).zone(i, ZoneSpec::new().generator(G::InitialAttenuation, 250)));
    let sf = Arc::new(b.build().unwrap());

    // The level at a time, in seconds, of a note released at 1 s.
    let play = |program: u8, key: u8| {
        let mut s = synth(&sf);
        s.send(Event::ProgramChange { channel: 0, program });
        s.send(on(0, key));
        s.schedule(u64::from(SR), Event::NoteOff { channel: 0, key }).unwrap();
        let out = render(&mut s, 2 * SR as usize);
        assert_eq!(s.active_voices(), 0);
        move |seconds: f64| f64::from(out[(seconds * f64::from(SR)) as usize].abs())
    };
    let db = |ratio: f64| 20.0 * ratio.log10();
    let level = play(0, 60);
    let peak = level(0.15);
    // Attack: linear, half way up at half its time.
    assert!(peak > 0.1 && (level(0.05) / peak - 0.5).abs() < 0.03, "{peak} {}", level(0.05));
    // Sustain: 200 cB down (19.2 dB, as the engine counts them: after
    // FluidSynth, on a scale of 96 dB), held until the release, which ends
    // the note.
    for seconds in [0.6, 0.99] {
        let down = db(level(seconds) / peak);
        assert!((down + 20.0).abs() < 1.0, "{down} dB at {seconds} s");
    }
    assert!(level(1.05) < level(0.99) * 0.5 && level(1.3) == 0.0);
    // The other zone sustains at its peak.
    let level = play(0, 70);
    assert!((level(0.15) / peak - 1.0).abs() < 0.01 && (level(0.9) / peak - 1.0).abs() < 0.01);
    // The preset's attenuation is added.
    let quiet = play(1, 70);
    assert!((db(quiet(0.9) / peak) + 10.0).abs() < 0.1, "{}", db(quiet(0.9) / peak));
}

/// B-SF-02: the bytes are a SoundFont 2 file that loads into the SoundFont
/// `build` gives, and plays the same.
#[test]
fn bytes_load_into_the_same_soundfont() {
    let (mut b, sample) = voices();
    // Something of everything: ranges, global zones, generators.
    let i = b.add_instrument(
        InstrumentSpec::new("layered")
            .global(ZoneSpec::new().velocity_range(1, 127).generator(G::Pan, -100).seconds(G::ReleaseVolEnv, 0.3))
            .zone(sample, ZoneSpec::new().key_range(0, 60).root_key(48))
            .zone(sample, ZoneSpec::new().key_range(55, 127).generator(G::ExclusiveClass, 3)),
    );
    b.add_preset(
        PresetSpec::new("Layered", 128, 7)
            .global(ZoneSpec::new().key_range(20, 100).generator(G::ReverbEffectsSend, 300))
            .zone(i, ZoneSpec::new().generator(G::FineTune, 25))
            .zone(i, ZoneSpec::new().velocity_range(64, 127).generator(G::CoarseTune, 12)),
    );
    let built = b.build().unwrap();
    let bytes = b.to_bytes().unwrap();
    let mut file = Vec::new();
    b.write(&mut file).unwrap();
    assert_eq!(file, bytes);
    let loaded = SoundFont::from_bytes(&bytes).unwrap();

    assert_eq!(format!("{built:?}"), format!("{loaded:?}"));
    assert_eq!(format!("{:?}", built.info()), format!("{:?}", loaded.info()));
    assert_eq!((loaded.info().name(), loaded.info().author()), ("Voices", Some("A singer")));
    assert_eq!(built.sample_data(), loaded.sample_data());
    assert_eq!(format!("{:?}", built.samples()), format!("{:?}", loaded.samples()));
    assert_eq!(format!("{:?}", built.instruments()), format!("{:?}", loaded.instruments()));
    assert_eq!(format!("{:?}", built.presets()), format!("{:?}", loaded.presets()));
    assert_eq!(loaded.presets().len(), 7);
    let layered = loaded.find_preset(128, 7).unwrap();
    assert_eq!(loaded.presets()[layered].name(), "Layered");
    // Keys 55 to 60 play both instrument zones, loud notes in both preset zones.
    assert_eq!(
        [(10, 100), (30, 30), (58, 30), (58, 100), (90, 100), (110, 100)]
            .map(|(k, v)| loaded.regions(layered, k, v).count()),
        [0, 1, 2, 4, 2, 0]
    );
    let region = loaded.regions(layered, 30, 30).next().unwrap();
    assert_eq!(
        [G::Pan, G::FineTune, G::ReverbEffectsSend, G::OverridingRootKey, G::ReleaseVolEnv]
            .map(|g| region.generator(g)),
        [-100, 25, 300, 48, -2084]
    );

    let play = |sf: SoundFont| {
        let mut s = synth(&Arc::new(sf));
        s.send(Event::ProgramChange { channel: 9, program: 7 });
        s.send(Event::ProgramChange { channel: 0, program: 4 });
        s.send(on(9, 58));
        s.send(on(0, 64));
        assert_eq!(s.active_voices(), 5);
        render(&mut s, 8000)
    };
    let out = play(built);
    assert!(rms(&out) > 0.05);
    assert_eq!(out, play(loaded));
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// 0 to `n`, mostly; now and then any value.
    fn upto(&mut self, n: u64) -> u64 {
        if self.next() % 16 == 0 { self.next() } else { self.next() % (n + 1) }
    }

    fn zone(&mut self) -> ZoneSpec {
        let mut zone = ZoneSpec::new();
        if self.next() % 3 == 0 {
            zone = zone.key_range(self.upto(127) as u8, self.upto(127) as u8);
        }
        if self.next() % 3 == 0 {
            zone = zone.velocity_range(self.upto(127) as u8, self.upto(127) as u8);
        }
        for _ in 0..self.next() % 4 {
            // Mostly generators every zone can set.
            let number = if self.next() % 8 == 0 {
                self.upto(60) % 61
            } else {
                [5, 8, 17, 34, 38, 48, 51, 52][self.next() as usize % 8]
            };
            let generator = G::from_number(number as u16).unwrap();
            zone = if self.next() % 4 == 0 {
                zone.seconds(generator, f32::from_bits(self.next() as u32))
            } else {
                zone.generator(generator, self.next() as i16)
            };
        }
        zone
    }
}

/// B-SF-01: whatever a builder is given, building gives an error, or a
/// SoundFont that its bytes load into, whose regions resolve and which
/// plays without non-finite output. Nothing panics.
#[test]
fn random_input_never_panics() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut built, mut failed) = (0, std::collections::HashSet::new());
    for _ in 0..3000 {
        let mut b = SoundFontBuilder::new();
        // One sample is another builder's: its first, so this builder has it
        // only when it has a sample of its own.
        let mut samples = vec![SoundFontBuilder::new().add_sample(SampleSpec::new("", vec![0i16; 2], 1))];
        let mut instruments = Vec::new();
        for _ in 0..rng.upto(3) % 6 {
            let len = (rng.upto(300) % 2000) as usize;
            let mut spec = if rng.next() % 2 == 0 {
                SampleSpec::new("s", (0..len).map(|_| rng.next() as i16).collect::<Vec<i16>>(), rng.upto(96000) as u32)
            } else {
                let points: Vec<f32> = (0..len).map(|_| f32::from_bits(rng.next() as u32)).collect();
                SampleSpec::from_f32("f", &points, rng.upto(96000) as u32)
            };
            if rng.next() % 2 == 0 {
                spec = spec.loop_points(rng.upto(len as u64) as u32, rng.upto(len as u64) as u32);
            }
            if rng.next() % 2 == 0 {
                spec = spec.original_pitch(rng.upto(127) as u8).pitch_correction(rng.next() as i8);
            }
            samples.push(b.add_sample(spec));
        }
        for _ in 0..rng.upto(2) % 5 {
            let mut spec = InstrumentSpec::new("instrument");
            if rng.next() % 4 == 0 {
                spec = spec.global(rng.zone());
            }
            for _ in 0..rng.upto(3) % 6 {
                let zone = rng.zone();
                let zone = if rng.next() % 2 == 0 { zone.loop_mode(LoopMode::Continuous) } else { zone };
                spec = spec.zone(samples[rng.next() as usize % samples.len()], zone);
            }
            instruments.push(b.add_instrument(spec));
        }
        for _ in 0..rng.upto(2) % 5 {
            let mut spec = PresetSpec::new("preset", rng.upto(1) as u16, rng.upto(3) as u8);
            if rng.next() % 4 == 0 {
                spec = spec.global(rng.zone());
            }
            if !instruments.is_empty() {
                for _ in 0..rng.upto(2) % 5 {
                    spec = spec.zone(instruments[rng.next() as usize % instruments.len()], rng.zone());
                }
            }
            b.add_preset(spec);
        }

        let bytes = b.to_bytes();
        let sf = match b.build() {
            Ok(sf) => sf,
            Err(Error::Build(e)) => {
                assert!(matches!(bytes, Err(Error::Build(ref other)) if *other == e));
                assert!(!e.to_string().is_empty());
                failed.insert(e.kind());
                continue;
            }
            Err(e) => panic!("the builder wrote a file the reader refuses: {e}"),
        };
        built += 1;
        let loaded = SoundFont::from_bytes(&bytes.unwrap()).unwrap();
        assert_eq!(format!("{:?}", sf.presets()), format!("{:?}", loaded.presets()));
        assert_eq!(sf.sample_data(), loaded.sample_data());

        let mut mods = ModList::new();
        for preset in 0..sf.presets().len() {
            for key in [0, 60, 127] {
                for region in sf.regions(preset, key, 100) {
                    for g in (0..61).filter_map(G::from_number) {
                        let _ = region.generator(g);
                    }
                    region.modulators(&mut mods);
                }
            }
        }
        let mut s = synth(&Arc::new(sf));
        for bank in 0..2 {
            for program in 0..4 {
                s.send(Event::ControlChange { channel: 0, controller: 0, value: bank });
                s.send(Event::ProgramChange { channel: 0, program });
                s.send(on(0, (rng.next() % 128) as u8));
                assert!(render(&mut s, 256).iter().all(|x| x.is_finite()));
            }
        }
    }
    // Both happen, and the mistakes are of many kinds.
    assert!(built > 100 && failed.len() >= 8, "{built} built; failed with {failed:?}");
    assert!(failed.contains(&BuildErrorKind::LoopPoints) && failed.contains(&BuildErrorKind::Generator));
}
