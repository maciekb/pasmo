//! Digital filter preview at 48 kHz, not a measurement of device output.
use crate::{Band, Profile, Shape};
use std::f64::consts::TAU;

pub const MIN_HZ: u32 = 20;
pub const MAX_HZ: u32 = 20_000;

pub fn position(hz: u32) -> f32 {
    (hz as f32 / MIN_HZ as f32).log10() / 3.
}

pub fn frequency(position: f32) -> u32 {
    (MIN_HZ as f32 * 10_f32.powf(3. * position.clamp(0., 1.))).round() as u32
}

impl Profile {
    pub fn flat() -> Self {
        Self {
            preamp: 0,
            bands: [32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000]
                .map(|hz| Band {
                    hz,
                    gain: 0,
                    q: 71,
                    shape: Shape::Peak,
                })
                .into(),
        }
    }

    pub fn response<const N: usize>(&self) -> [f32; N] {
        let mut db = [self.preamp as f32 / 10.; N];
        for band in &self.bands {
            if band.gain == 0 || band.q == 0 || !(MIN_HZ..=MAX_HZ).contains(&band.hz) {
                continue;
            }
            let (num, den) = coefficients(*band);
            for (i, value) in db.iter_mut().enumerate() {
                let x = i as f64 / (N - 1).max(1) as f64;
                let w = TAU * MIN_HZ as f64 * 10_f64.powf(x * 3.) / 48_000.;
                let (s, c) = w.sin_cos();
                // Multiply the transfer function by exp(i*w) before taking its magnitude.
                let power = |[a, b, d]: [f64; 3]| ((a + d) * c + b).powi(2) + ((a - d) * s).powi(2);
                *value += (10. * (power(num) / power(den)).log10()) as f32;
            }
        }
        db
    }
}

// RBJ biquads, with Q controlling the transition for shelf filters as well.
fn coefficients(band: Band) -> ([f64; 3], [f64; 3]) {
    let (sin, cos) = (TAU * band.hz as f64 / 48_000.).sin_cos();
    let a = 10_f64.powf(band.gain as f64 / 400.);
    let alpha = sin * 50. / band.q as f64;
    if band.shape == Shape::Peak {
        let terms = |t| [1. + t, -2. * cos, 1. - t];
        return (terms(alpha * a), terms(alpha / a));
    }
    let sign = if band.shape == Shape::LowShelf {
        1.
    } else {
        -1.
    };
    let p = a + 1.;
    let m = a - 1.;
    let slope = 2. * a.sqrt() * alpha;
    let n = p - sign * m * cos;
    let d = p + sign * m * cos;
    (
        [
            a * (n + slope),
            2. * a * (sign * m - p * cos),
            a * (n - slope),
        ],
        [d + slope, -2. * (sign * m + p * cos), d - slope],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logarithmic_axis_preserves_frequency_and_limits() {
        for hz in [20, 32, 440, 1000, 12_345, 20_000] {
            assert_eq!(frequency(position(hz)), hz);
        }
        assert_eq!((frequency(-0.2), frequency(1.1)), (20, 20_000));
    }

    #[test]
    fn relative_levels_include_preamp_and_filter_direction() {
        let mut profile = Profile::flat();
        profile.preamp = -30;
        assert_eq!(profile.response::<4>(), [-3.; 4]);
        profile.bands[0] = Band {
            hz: 2000,
            gain: 60,
            q: 71,
            shape: Shape::Peak,
        };
        let db = profile.response::<4>();
        assert!((db[2] - 3.).abs() < 0.001);
        for shape in [Shape::LowShelf, Shape::HighShelf] {
            profile.bands[0].shape = shape;
            let db = profile.response::<4>();
            assert!(db[2].abs() < 0.001);
            let sign = if shape == Shape::LowShelf { 1. } else { -1. };
            assert!(sign * db[0] > 2.9 && sign * db[3] < -2.9);
        }
    }
}
