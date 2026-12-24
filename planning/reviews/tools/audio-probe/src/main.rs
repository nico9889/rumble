//! Stand-alone probe of rumble's capture DSP. Compiles the product's own `dsp.rs` and `vad.rs`.
//! `trace IN.raw OUT.f32`: one row of [`COLUMNS`] f32 for each 10 ms.
//! `gain NS IN.raw OPEN.u8 OUT.raw`: denoise, then the AGC only on the 20 ms frames whose byte in OPEN is 1.
#![allow(dead_code)]
mod audio {
    pub const SAMPLE_RATE: u32 = 48_000;
    pub const FRAME_MS: u64 = 20;
    pub const FRAME_SAMPLES: usize = 960;
    pub const SAMPLES_PER_10MS: usize = 480;
    #[path = "../../../../../../crates/rumble/src/audio/convert.rs"]
    pub mod convert;
    #[path = "../../../../../../crates/rumble/src/audio/meter.rs"]
    pub mod meter;
    #[path = "../../../../../../crates/rumble/src/audio/dsp.rs"]
    pub mod dsp;
    #[path = "../../../../../../crates/rumble/src/audio/vad.rs"]
    pub mod vad;
}
use audio::dsp::{DspStage, NoiseOptions, NsFilter, NsLevel};
use audio::vad::Vad;
use sonora_agc2::vad_wrapper::VoiceActivityDetectorWrapper;
use std::{env, fs, io};

const H: usize = 480;
const OFF: NoiseOptions = NoiseOptions { filter: NsFilter::Off, level: NsLevel::High };
const fn standard(level: NsLevel) -> NoiseOptions {
    NoiseOptions { filter: NsFilter::Standard, level }
}
const fn rnnoise(level: NsLevel) -> NoiseOptions {
    NoiseOptions { filter: NsFilter::RnNoise, level }
}
type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn read(path: &str) -> io::Result<Vec<i16>> {
    Ok(fs::read(path)?.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect())
}
fn rms_db(x: &[i16]) -> f32 {
    let e = x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len() as f64;
    (10.0 * (e / 32768f64.powi(2)).max(1e-10).log10()) as f32
}
fn peak_db(x: &[i16]) -> f32 {
    20.0 * (f32::from(x.iter().map(|s| s.saturating_abs()).max().unwrap_or(0)).max(0.3) / 32768.0).log10()
}
fn vad() -> VoiceActivityDetectorWrapper {
    VoiceActivityDetectorWrapper::new(sonora_simd::detect_backend(), 48_000)
}
fn p10(v: &mut VoiceActivityDetectorWrapper, x: &[i16]) -> f32 {
    v.analyze(&x.iter().map(|&s| f32::from(s)).collect::<Vec<_>>())
}
/// 48 kHz to 16 kHz by averaging three samples (crude, enough for a detector), cut in frames of 256.
#[derive(Default)]
struct Ear { det: earshot::Detector, buf: Vec<i16>, last: f32 }
impl Ear {
    fn feed(&mut self, x: &[i16]) -> f32 {
        self.buf.extend(x.as_chunks::<3>().0.iter().map(|c| (c.iter().map(|&s| i32::from(s)).sum::<i32>() / 3) as i16));
        while self.buf.len() >= 256 {
            let f: Vec<i16> = self.buf.drain(..256).collect();
            self.last = self.det.predict(&f[..]).as_f32();
        }
        self.last
    }
}
fn nnn(st: &mut nnnoiseless::DenoiseState, x: &[i16]) -> (Vec<i16>, f32) {
    let i: Vec<f32> = x.iter().map(|&s| f32::from(s)).collect();
    let mut o = [0f32; H];
    let p = st.process_frame(&mut o, &i);
    (o.iter().map(|&s| s.round().clamp(-32768.0, 32767.0) as i16).collect(), p)
}
fn denoise(d: &mut DspStage, f: &[i16]) -> Vec<i16> {
    let mut v = f.to_vec();
    d.set_delay_ms(60);
    d.suppress_noise(&mut v);
    d.process_render(&[0; 960]);
    v
}

fn trace(input: &str, out: &str) -> Res<()> {
    let pcm = read(input)?;
    let levels = [OFF, standard(NsLevel::Low), standard(NsLevel::Moderate), standard(NsLevel::High), standard(NsLevel::VeryHigh)];
    let mut ns: Vec<_> = levels.iter().map(|&l| DspStage::new(48_000, true, l, false, 0.0)).collect();
    let mut ns_no_aec = DspStage::new(48_000, false, standard(NsLevel::High), false, 0.0);
    let mut vads: Vec<_> = (0..levels.len()).map(|_| vad()).collect();
    let (mut v_raw, mut v_noaec, mut v_nnn, mut product) = (vad(), vad(), vad(), Vad::new(48_000));
    let mut st = nnnoiseless::DenoiseState::new();
    let mut st2 = nnnoiseless::DenoiseState::new();
    let (mut ear_raw, mut ear_ns, mut ear_nnn) = (Ear::default(), Ear::default(), Ear::default());
    let mut rows: Vec<f32> = Vec::new();
    for f in pcm.as_chunks::<960>().0 {
        let outs: Vec<Vec<i16>> = ns.iter_mut().map(|d| denoise(d, f)).collect();
        let na = denoise(&mut ns_no_aec, f);
        let p20 = product.analyze_20ms_frame(&outs[3]);
        for h in 0..2 {
            let r = h * H..(h + 1) * H;
            let x = &f[r.clone()];
            rows.extend([rms_db(x), peak_db(x), p10(&mut v_raw, x)]);
            for (o, v) in outs.iter().zip(&mut vads) {
                rows.extend([rms_db(&o[r.clone()]), peak_db(&o[r.clone()]), p10(v, &o[r.clone()])]);
            }
            rows.extend([rms_db(&na[r.clone()]), p10(&mut v_noaec, &na[r.clone()])]);
            let (o, p) = nnn(&mut st, x);
            rows.extend([rms_db(&o), peak_db(&o), p, p10(&mut v_nnn, &o)]);
            let (_, p2) = nnn(&mut st2, &outs[3][r.clone()]); // RNNoise's probability behind the present suppression
            rows.extend([p2, ear_raw.feed(x), ear_ns.feed(&outs[3][r.clone()]), ear_nnn.feed(&o), p20]);
        }
    }
    fs::write(out, rows.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>())?;
    Ok(())
}
/// The candidates for RNNoise in the product: which signal it gets, and which one the voice activity gets.
/// Writes the audio of the chains to `OUT.<chain>.raw` and one row of f32 for each 10 ms to `OUT.f32`: rms, peak and voice
/// activity of the input and of each chain, then RNNoise's own probability.
fn chains(input: &str, out: &str) -> Res<()> {
    let pcm = read(input)?;
    let stage = |level| DspStage::new(48_000, true, level, false, 0.0);
    let (mut aec, mut high) = (stage(OFF), stage(standard(NsLevel::High)));
    let mut product = stage(rnnoise(NsLevel::Moderate)); // "both"
    let mut low = stage(standard(NsLevel::Low));
    let (mut product_low, mut product_high) = (stage(rnnoise(NsLevel::Low)), stage(rnnoise(NsLevel::High)));
    let both = |d: &mut DspStage, f: &[i16]| {
        let mut v = denoise(d, f);
        d.remove_noise(&mut v);
        v
    };
    let mut own_state = nnnoiseless::DenoiseState::new();
    let names = ["in", "aec", "high", "rnn", "low+rnn", "both", "low", "high+rnn"];
    let mut audio: Vec<Vec<i16>> = vec![Vec::new(); names.len()];
    let mut vads: Vec<_> = names.iter().map(|_| vad()).collect();
    let mut rows: Vec<f32> = Vec::new();
    for f in pcm.as_chunks::<960>().0 {
        let (a, h) = (denoise(&mut aec, f), denoise(&mut high, f));
        let mut n = denoise(&mut product, f);
        product.remove_noise(&mut n);
        let l = denoise(&mut low, f);
        let (nl, nh) = (both(&mut product_low, f), both(&mut product_high, f));
        for i in 0..2 {
            let r = i * H..(i + 1) * H;
            let (rnn, own) = nnn(&mut own_state, &a[r.clone()]);
            for (k, x) in [&f[r.clone()], &a[r.clone()], &h[r.clone()], &rnn[..], &nl[r.clone()], &n[r.clone()], &l[r.clone()], &nh[r.clone()]].into_iter().enumerate() {
                rows.extend([rms_db(x), peak_db(x), p10(&mut vads[k], x)]);
                audio[k].extend_from_slice(x);
            }
            rows.push(own);
        }
    }
    for (name, x) in names.iter().zip(&audio) {
        fs::write(format!("{out}.{name}.raw"), x.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>())?;
    }
    fs::write(format!("{out}.f32"), rows.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>())?;
    Ok(())
}
/// The denoised audio alone, and the time each stage takes for 10 ms.
fn dump(stage: &str, input: &str, out: &str) -> Res<()> {
    let pcm = read(input)?;
    let mut st = nnnoiseless::DenoiseState::new();
    let level = match stage {
        "aec" => OFF,
        "rnnoise" | "rnnoise-no-aec" => rnnoise(NsLevel::Moderate),
        _ => standard(NsLevel::High),
    };
    let mut d = DspStage::new(48_000, matches!(stage, "webrtc" | "aec" | "rnnoise"), level, false, 0.0);
    let (mut v, mut ear) = (vad(), Ear::default());
    let mut o: Vec<i16> = Vec::with_capacity(pcm.len());
    let start = std::time::Instant::now();
    for f in pcm.as_chunks::<960>().0 {
        match stage {
            "nnn" => for h in f.as_chunks::<H>().0 { o.extend(nnn(&mut st, h).0) },
            "webrtc" | "aec" | "ns" => o.extend(denoise(&mut d, f)),
            "rnnoise" | "rnnoise-no-aec" => {
                let mut v = denoise(&mut d, f);
                d.remove_noise(&mut v);
                o.extend(v);
            }
            "vad" => for h in f.as_chunks::<H>().0 { o.push((p10(&mut v, h) * 100.0) as i16) },
            "ear" => for h in f.as_chunks::<H>().0 { o.push((ear.feed(h) * 100.0) as i16) },
            _ => return Err("stage?".into()),
        }
    }
    println!("{stage}: {:.1} us per 10 ms", start.elapsed().as_secs_f64() * 1e6 / (pcm.len() / H) as f64);
    fs::write(out, o.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>())?;
    Ok(())
}
fn gain(max_db: f32, denoiser: &str, input: &str, open: &str, out: &str) -> Res<()> {
    let (pcm, open) = (read(input)?, fs::read(open)?);
    let mut d = DspStage::new(48_000, true, standard(NsLevel::High), true, max_db);
    let mut st = nnnoiseless::DenoiseState::new();
    let mut o = Vec::new();
    for (f, &open) in pcm.as_chunks::<960>().0.iter().zip(&open) {
        let mut v = match denoiser {
            "nnn" => f.as_chunks::<H>().0.iter().flat_map(|h| nnn(&mut st, h).0).collect(),
            _ => denoise(&mut d, f),
        };
        if open == 1 { d.apply_gain(&mut v) } else { v.fill(0) }
        o.extend(v.iter().flat_map(|s| s.to_le_bytes()));
    }
    fs::write(out, o)?;
    Ok(())
}
/// The level in dBFS that the AGC gives to each 10 ms, started at `initial` dB of gain, on denoised open frames only.
fn agc_start(initial: f32, input: &str, open: &str, out: &str) -> Res<()> {
    use sonora::config::{AdaptiveDigital, GainController2};
    let (pcm, open) = (read(input)?, fs::read(open)?);
    let sc = sonora::StreamConfig::new(48_000, 1);
    let mut agc = sonora::AudioProcessing::builder()
        .config(sonora::Config {
            gain_controller2: Some(GainController2 {
                adaptive_digital: Some(AdaptiveDigital { initial_gain_db: initial, ..Default::default() }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .capture_config(sc)
        .build();
    let mut d = DspStage::new(48_000, true, standard(NsLevel::High), false, 0.0);
    let mut rows: Vec<f32> = Vec::new();
    for (f, &open) in pcm.as_chunks::<960>().0.iter().zip(&open) {
        let v = denoise(&mut d, f);
        for h in v.as_chunks::<H>().0 {
            let mut o = [0i16; H];
            if open == 1 { agc.process_capture_i16(h, &mut o)?; }
            rows.extend([rms_db(h), rms_db(&o), peak_db(&o)]);
        }
    }
    fs::write(out, rows.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>())?;
    Ok(())
}
fn main() -> Res<()> {
    let a: Vec<String> = env::args().skip(1).collect();
    match a.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["trace", i, o] => trace(i, o),
        ["chains", i, o] => chains(i, o),
        ["agc-start", g, i, m, o] => agc_start(g.parse()?, i, m, o),
        ["dump", s, i, o] => dump(s, i, o),
        ["gain", db, den, i, m, o] => gain(db.parse()?, den, i, m, o),
        _ => Err("usage: trace IN OUT | chains IN OUT | dump (nnn|webrtc|aec|ns|rnnoise|rnnoise-no-aec|vad|ear) IN OUT | agc-start DB IN OPEN OUT | gain MAX_DB (webrtc|nnn) IN OPEN OUT".into()),
    }
}
