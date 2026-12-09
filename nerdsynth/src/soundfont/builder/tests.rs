//! Tests of the builder's checks (B-SF-01) and of what it writes (B-SF-02,
//! B-SF-03). Playing what it builds is tested in `tests/builder.rs`.

use super::*;
use crate::soundfont::GeneratorType as G;

fn sample() -> SampleSpec {
    SampleSpec::new("s", vec![1000; 100], 44100)
}

/// A builder with one sample, one instrument playing it and one preset
/// (0:0) playing that, each changed by its closure first.
fn with(
    sample_spec: SampleSpec,
    instrument: impl FnOnce(InstrumentSpec, SampleId) -> InstrumentSpec,
    preset: impl FnOnce(PresetSpec, InstrumentId) -> PresetSpec,
) -> SoundFontBuilder {
    let mut b = SoundFontBuilder::new();
    let s = b.add_sample(sample_spec);
    let i = b.add_instrument(instrument(InstrumentSpec::new("i"), s));
    b.add_preset(preset(PresetSpec::new("p", 0, 0), i));
    b
}

fn plain_instrument(i: InstrumentSpec, s: SampleId) -> InstrumentSpec {
    i.zone(s, ZoneSpec::new())
}

fn plain_preset(p: PresetSpec, i: InstrumentId) -> PresetSpec {
    p.zone(i, ZoneSpec::new())
}

fn of_sample(spec: SampleSpec) -> SoundFontBuilder {
    with(spec, plain_instrument, plain_preset)
}

fn of_instrument_zone(zone: ZoneSpec) -> SoundFontBuilder {
    with(sample(), |i, s| i.zone(s, zone), plain_preset)
}

fn of_preset_zone(zone: ZoneSpec) -> SoundFontBuilder {
    with(sample(), plain_instrument, |p, i| p.zone(i, zone))
}

/// The kind of the error building gives, by every way of building.
#[track_caller]
fn kind(b: &SoundFontBuilder) -> BuildErrorKind {
    let kinds = [b.build().map(drop), b.to_bytes().map(drop), b.write(Vec::new())].map(|r| match r {
        Err(Error::Build(e)) => {
            assert!(e.to_string().starts_with("cannot build the SoundFont: "), "{e}");
            e.kind()
        }
        other => panic!("not a build error: {other:?}"),
    });
    assert!(kinds[0] == kinds[1] && kinds[1] == kinds[2], "{kinds:?}");
    kinds[0]
}

#[test]
fn a_plain_soundfont_builds() {
    let sf = of_sample(sample()).build().unwrap();
    assert_eq!((sf.presets().len(), sf.instruments().len(), sf.samples().len()), (1, 1, 1));
    assert_eq!(sf.find_preset(0, 0), Some(0));
    assert_eq!(sf.regions(0, 60, 100).count(), 1);
    assert_eq!(sf.info().version(), (2, 1));
    assert_eq!(sf.info().sound_engine(), "EMU8000");
    assert_eq!(sf.info().name(), "Untitled");
    assert_eq!(sf.info().software(), Some("NerdSynth"));
    assert_eq!(sf.info().author(), None);
}

/// An empty builder is a SoundFont without presets, not an error.
#[test]
fn nothing_builds_into_an_empty_soundfont() {
    let sf = SoundFontBuilder::new().build().unwrap();
    assert!(sf.presets().is_empty() && sf.samples().is_empty() && sf.sample_data().is_empty());
}

#[test]
fn samples_are_checked() {
    for len in [0, 1] {
        assert_eq!(kind(&of_sample(SampleSpec::new("s", vec![0; len], 44100))), BuildErrorKind::SampleTooShort);
    }
    assert_eq!(kind(&of_sample(SampleSpec::from_f32("s", &[], 44100))), BuildErrorKind::SampleTooShort);
    assert!(of_sample(SampleSpec::new("s", vec![0; 2], 1)).build().is_ok());
    assert_eq!(kind(&of_sample(SampleSpec::new("s", vec![0; 100], 0))), BuildErrorKind::SampleRate);
    assert_eq!(kind(&of_sample(sample().original_pitch(128))), BuildErrorKind::OriginalPitch);
    assert_eq!(kind(&of_sample(sample().original_pitch(255))), BuildErrorKind::OriginalPitch);
    assert!(of_sample(sample().original_pitch(127).pitch_correction(-128)).build().is_ok());
    // A sample no zone plays is checked as well.
    let mut b = of_sample(sample());
    b.add_sample(SampleSpec::new("unused", vec![], 44100));
    assert_eq!(kind(&b), BuildErrorKind::SampleTooShort);
}

#[test]
fn loops_are_checked() {
    for (start, end) in [(0, 101), (50, 51), (50, 50), (60, 50), (100, 102), (u32::MAX, u32::MAX), (0, u32::MAX)] {
        assert_eq!(kind(&of_sample(sample().loop_points(start, end))), BuildErrorKind::LoopPoints, "{start} {end}");
    }
    for (start, end) in [(0, 100), (0, 2), (98, 100), (10, 90)] {
        assert!(of_sample(sample().loop_points(start, end)).build().is_ok(), "{start} {end}");
    }
}

#[test]
fn ranges_are_checked() {
    for (low, high) in [(61, 60), (0, 128), (200, 255), (128, 128)] {
        assert_eq!(kind(&of_instrument_zone(ZoneSpec::new().key_range(low, high))), BuildErrorKind::KeyRange);
        assert_eq!(kind(&of_preset_zone(ZoneSpec::new().key_range(low, high))), BuildErrorKind::KeyRange);
        assert_eq!(kind(&of_instrument_zone(ZoneSpec::new().velocity_range(low, high))), BuildErrorKind::VelocityRange);
        assert_eq!(kind(&of_preset_zone(ZoneSpec::new().velocity_range(low, high))), BuildErrorKind::VelocityRange);
        let global = ZoneSpec::new().key_range(low, high);
        assert_eq!(
            kind(&with(sample(), |i, s| i.global(global).zone(s, ZoneSpec::new()), plain_preset)),
            BuildErrorKind::KeyRange
        );
        let global = ZoneSpec::new().velocity_range(low, high);
        assert_eq!(
            kind(&with(sample(), plain_instrument, |p, i| p.global(global).zone(i, ZoneSpec::new()))),
            BuildErrorKind::VelocityRange
        );
    }
    let sf = of_instrument_zone(ZoneSpec::new().key_range(60, 60).velocity_range(0, 127)).build().unwrap();
    assert_eq!((sf.regions(0, 60, 1).count(), sf.regions(0, 61, 1).count()), (1, 0));
}

/// Every generator is either set, as the built SoundFont shows, or
/// refused, at each level.
#[test]
fn generators_are_checked_by_level() {
    let unused = [14, 18, 19, 20, 42, 49, 55, 59, 60];
    let own_methods = [41, 43, 44, 53];
    let instrument_only = [0, 1, 2, 3, 4, 12, 45, 46, 47, 50, 54, 57, 58];
    for g in (0..61).filter_map(G::from_number) {
        let n = g as u16;
        let refused = unused.contains(&n) || own_methods.contains(&n);
        for global in [false, true] {
            let zone = ZoneSpec::new().generator(g, 1);
            let b = if global {
                with(sample(), |i, s| i.global(zone).zone(s, ZoneSpec::new()), plain_preset)
            } else {
                of_instrument_zone(zone)
            };
            assert_eq!(b.build().is_err(), refused, "instrument, {g:?}");
            if refused {
                assert_eq!(kind(&b), BuildErrorKind::Generator);
            }

            let zone = ZoneSpec::new().generator(g, 1);
            let b = if global {
                with(sample(), plain_instrument, |p, i| p.global(zone).zone(i, ZoneSpec::new()))
            } else {
                of_preset_zone(zone)
            };
            let refused = refused || instrument_only.contains(&n);
            assert_eq!(b.build().is_err(), refused, "preset, {g:?}");
            if refused {
                assert_eq!(kind(&b), BuildErrorKind::Generator);
            }
        }
    }
    assert_eq!(kind(&of_preset_zone(ZoneSpec::new().loop_mode(LoopMode::Continuous))), BuildErrorKind::Generator);
    assert_eq!(kind(&of_preset_zone(ZoneSpec::new().root_key(60))), BuildErrorKind::Generator);
}

/// Generators reach the regions: the later of two counts, a zone's own
/// counts over the global zone's, and the preset's are added.
#[test]
fn generators_reach_the_regions() {
    let b = with(
        sample(),
        |i, s| {
            i.global(ZoneSpec::new().generator(G::Pan, 100).generator(G::InitialAttenuation, 50))
                .zone(s, ZoneSpec::new().key_range(0, 59).generator(G::Pan, -200).generator(G::Pan, -300))
                .zone(s, ZoneSpec::new().key_range(60, 127).loop_mode(LoopMode::UntilRelease).root_key(72))
        },
        |p, i| p.global(ZoneSpec::new().generator(G::Pan, 10)).zone(i, ZoneSpec::new().generator(G::CoarseTune, -12)),
    );
    let sf = b.build().unwrap();
    let low = sf.regions(0, 40, 100).next().unwrap();
    assert_eq!((low.generator(G::Pan), low.generator(G::InitialAttenuation)), (-290, 50));
    assert_eq!((low.generator(G::SampleModes), low.generator(G::OverridingRootKey)), (0, -1));
    let high = sf.regions(0, 80, 100).next().unwrap();
    assert_eq!((high.generator(G::Pan), high.generator(G::CoarseTune)), (110, -12));
    assert_eq!((high.generator(G::SampleModes), high.generator(G::OverridingRootKey)), (3, 72));
}

#[test]
fn seconds_are_timecents() {
    let zone = ZoneSpec::new()
        .seconds(G::AttackVolEnv, 1.0)
        .seconds(G::HoldVolEnv, 0.5)
        .seconds(G::DecayVolEnv, 2.0)
        .seconds(G::ReleaseVolEnv, 0.0)
        .seconds(G::DelayVolEnv, f32::NAN)
        .seconds(G::AttackModEnv, f32::INFINITY)
        .seconds(G::DecayModEnv, -1.0)
        .seconds(G::ReleaseModEnv, 1e-9)
        .seconds(G::HoldModEnv, 0.01);
    let sf = of_instrument_zone(zone).build().unwrap();
    let r = sf.regions(0, 60, 100).next().unwrap();
    let values = [
        (G::AttackVolEnv, 0),
        (G::HoldVolEnv, -1200),
        (G::DecayVolEnv, 1200),
        (G::ReleaseVolEnv, -12000),
        (G::DelayVolEnv, -12000),
        (G::AttackModEnv, 8000),
        (G::DecayModEnv, -12000),
        (G::ReleaseModEnv, -12000),
        (G::HoldModEnv, -7973),
    ];
    for (g, value) in values {
        assert_eq!(r.generator(g), value, "{g:?}");
    }
}

#[test]
fn links_are_checked() {
    let mut other = SoundFontBuilder::new();
    other.add_sample(sample());
    let foreign_sample = other.add_sample(sample());
    other.add_instrument(InstrumentSpec::new("a").zone(foreign_sample, ZoneSpec::new()));
    let foreign_instrument = other.add_instrument(InstrumentSpec::new("b").zone(foreign_sample, ZoneSpec::new()));

    assert_eq!(
        kind(&with(sample(), |i, _| i.zone(foreign_sample, ZoneSpec::new()), plain_preset)),
        BuildErrorKind::UnknownSample
    );
    assert_eq!(
        kind(&with(sample(), plain_instrument, |p, _| p.zone(foreign_instrument, ZoneSpec::new()))),
        BuildErrorKind::UnknownInstrument
    );
    assert_eq!(kind(&with(sample(), |i, _| i, plain_preset)), BuildErrorKind::NoZones);
    assert_eq!(kind(&with(sample(), |i, _| i.global(ZoneSpec::new()), plain_preset)), BuildErrorKind::NoZones);
    assert_eq!(kind(&with(sample(), plain_instrument, |p, _| p)), BuildErrorKind::NoZones);
    assert_eq!(kind(&with(sample(), plain_instrument, |p, _| p.global(ZoneSpec::new()))), BuildErrorKind::NoZones);
}

#[test]
fn presets_are_checked() {
    let mut b = of_sample(sample());
    b.add_preset(PresetSpec::new("high", 0, 128).zone(InstrumentId(0), ZoneSpec::new()));
    assert_eq!(kind(&b), BuildErrorKind::Program);

    let mut b = of_sample(sample());
    b.add_preset(PresetSpec::new("again", 0, 0).zone(InstrumentId(0), ZoneSpec::new()));
    assert_eq!(kind(&b), BuildErrorKind::DuplicatePreset);

    // Any bank goes, and the same program in another bank.
    let mut b = of_sample(sample());
    for bank in [1, 128, u16::MAX] {
        b.add_preset(PresetSpec::new("other", bank, 0).zone(InstrumentId(0), ZoneSpec::new()));
    }
    b.add_preset(PresetSpec::new("last", 0, 127).zone(InstrumentId(0), ZoneSpec::new()));
    let sf = b.build().unwrap();
    assert_eq!((sf.find_preset(u16::MAX, 0), sf.find_preset(0, 127), sf.find_preset(2, 0)), (Some(3), Some(4), None));
}

/// What 16 bits cannot index is refused, and the most they can index
/// builds and loads.
#[test]
fn sixteen_bit_indices_are_checked() {
    let many = |samples: usize| {
        let mut b = of_sample(sample());
        for _ in 1..samples {
            b.add_sample(SampleSpec::new("", vec![0; 2], 8000));
        }
        b
    };
    assert_eq!(many(65535).build().unwrap().samples().len(), 65535);
    assert_eq!(kind(&many(65536)), BuildErrorKind::TooLarge);

    let many = |instruments: usize| {
        let mut b = of_sample(sample());
        for _ in 1..instruments {
            b.add_instrument(InstrumentSpec::new("").zone(SampleId(0), ZoneSpec::new()));
        }
        b
    };
    assert_eq!(many(65535).build().unwrap().instruments().len(), 65535);
    assert_eq!(kind(&many(65536)), BuildErrorKind::TooLarge);

    // Zones: 65535 with a global zone among them, and one more.
    let many = |zones: usize| {
        with(
            sample(),
            |mut i, s| {
                i = i.global(ZoneSpec::new());
                for _ in 1..zones {
                    i = i.zone(s, ZoneSpec::new());
                }
                i
            },
            plain_preset,
        )
    };
    assert_eq!(many(65535).build().unwrap().instruments()[0].zone_count(), 65534);
    assert_eq!(kind(&many(65536)), BuildErrorKind::TooLarge);

    let many = |presets: usize| {
        let mut b = of_sample(sample());
        for n in 1..presets {
            b.add_preset(PresetSpec::new("", (n / 128) as u16, (n % 128) as u8).zone(InstrumentId(0), ZoneSpec::new()));
        }
        b
    };
    assert_eq!(many(65535).build().unwrap().presets().len(), 65535);
    assert_eq!(kind(&many(65536)), BuildErrorKind::TooLarge);

    // Generators: each zone here has two, its sample and its pan.
    let many = |zones: usize| {
        with(
            sample(),
            |mut i, s| {
                for _ in 0..zones {
                    i = i.zone(s, ZoneSpec::new().generator(G::Pan, 1));
                }
                i
            },
            plain_preset,
        )
    };
    assert_eq!(many(32767).build().unwrap().instruments()[0].zone_count(), 32767);
    assert_eq!(kind(&many(32768)), BuildErrorKind::TooLarge);
}

/// No more regions than the reader takes.
#[test]
fn regions_are_bounded() {
    let many = |preset_zones: usize| {
        with(
            sample(),
            |mut i, s| {
                for _ in 0..1024 {
                    i = i.zone(s, ZoneSpec::new());
                }
                i
            },
            |mut p, i| {
                for _ in 0..preset_zones {
                    p = p.zone(i, ZoneSpec::new());
                }
                p
            },
        )
    };
    assert!(many(1024).build().is_ok());
    assert_eq!(kind(&many(1025)), BuildErrorKind::TooLarge);
}

/// B-SF-03: floating-point points are scaled to 16 bits and clamped.
#[test]
fn f32_points_are_clamped() {
    let points = [0.0, 0.5, -0.5, 1.0, -1.0, 2.0, -2.0, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 1e-9];
    let sf = of_sample(SampleSpec::from_f32("f", &points, 44100)).build().unwrap();
    assert_eq!(sf.sample_data()[..11], [0, 16384, -16384, 32767, -32767, 32767, -32767, 32767, -32767, 0, 0]);
}

/// B-SF-02: each sample is followed by 46 zero points, positions are
/// absolute, and a sample without loop points has a loop of no points.
#[test]
fn the_bytes_are_laid_out_as_the_specification_says() {
    let mut b = SoundFontBuilder::new();
    let first = b.add_sample(SampleSpec::new("first", vec![7; 100], 22050).original_pitch(69).pitch_correction(-30));
    let second = b.add_sample(SampleSpec::new("second", vec![9; 51], 48000).loop_points(10, 40));
    b.add_instrument(InstrumentSpec::new("i").zone(first, ZoneSpec::new()).zone(second, ZoneSpec::new()));
    let bytes = b.to_bytes().unwrap();
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize, bytes.len() - 8);
    assert_eq!(bytes.len() % 2, 0);
    let mut written = Vec::new();
    b.write(&mut written).unwrap();
    assert_eq!(written, bytes);

    let sf = SoundFont::from_bytes(&bytes).unwrap();
    let data = sf.sample_data();
    assert_eq!(data.len(), 100 + 46 + 51 + 46);
    assert!(data[..100].iter().all(|&p| p == 7) && data[100..146].iter().all(|&p| p == 0));
    assert!(data[146..197].iter().all(|&p| p == 9) && data[197..].iter().all(|&p| p == 0));
    let [a, z] = sf.samples() else { panic!() };
    assert_eq!((a.name(), a.start(), a.end(), a.loop_start(), a.loop_end()), ("first", 0, 100, 0, 0));
    assert_eq!((a.sample_rate(), a.original_pitch(), a.pitch_correction()), (22050, 69, -30));
    assert_eq!((z.name(), z.start(), z.end(), z.loop_start(), z.loop_end()), ("second", 146, 197, 156, 186));
    assert_eq!((z.sample_rate(), z.original_pitch(), z.pitch_correction()), (48000, 60, 0));
    assert_eq!((a.kind(), a.link(), sf.sample_data24()), (crate::soundfont::SampleKind::Mono, 0, None));
}

/// B-SF-02: names are cut to 20 bytes and texts to their chunk's limit,
/// between characters, and at a zero character.
#[test]
fn names_and_texts_are_cut_at_character_boundaries() {
    let mut b = SoundFontBuilder::new();
    b.name(&"名".repeat(100)).author("a\0b").copyright("").comment(&"é".repeat(40000)).software("tool");
    b.product("product").creation_date("December 9, 2026");
    let s = b.add_sample(SampleSpec::new("twenty bytes exactly!", vec![0; 10], 44100));
    let i = b.add_instrument(InstrumentSpec::new("音色音色音色音色").zone(s, ZoneSpec::new()));
    b.add_preset(PresetSpec::new("ab\0cd", 0, 0).zone(i, ZoneSpec::new()));
    let sf = b.build().unwrap();
    assert_eq!(sf.samples()[0].name(), "twenty bytes exactly");
    // Six characters of three bytes; the seventh would pass 20 bytes.
    assert_eq!(sf.instruments()[0].name(), "音色音色音色");
    assert_eq!(sf.presets()[0].name(), "ab");
    let info = sf.info();
    assert_eq!(info.name(), "名".repeat(85));
    assert_eq!((info.author(), info.copyright(), info.software()), (Some("a"), Some(""), Some("tool")));
    assert_eq!((info.product(), info.creation_date()), (Some("product"), Some("December 9, 2026")));
    assert_eq!(info.comment().map(str::len), Some(65534));
}

#[test]
fn debug_output_is_a_summary() {
    let b = of_sample(SampleSpec::new("long", vec![0; 100_000], 44100));
    let text = format!("{b:?} {:?}", SampleSpec::new("long", vec![0; 100_000], 44100));
    assert!(text.len() < 400 && text.contains("100000"), "{text}");
}

/// Building changes nothing: more can be added and built again.
#[test]
fn a_builder_builds_again() {
    let mut b = of_sample(sample());
    let first = b.to_bytes().unwrap();
    assert_eq!(b.to_bytes().unwrap(), first);
    b.add_preset(PresetSpec::new("more", 0, 1).zone(InstrumentId(0), ZoneSpec::new()));
    assert_eq!(b.build().unwrap().presets().len(), 2);
    // A failed build leaves it usable too.
    b.add_sample(SampleSpec::new("bad", vec![], 44100));
    assert_eq!(kind(&b), BuildErrorKind::SampleTooShort);
}
