//! Ready-made choices for how much of this PC macOS gets.

use crate::{Config, check, config::MIN_MEMORY_MB, host};

/// Windows does not tell on every system, so expect a small PC then.
const UNKNOWN_MEMORY_GB: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Light,
    Balanced,
    Max,
}

/// What a preset gives to macOS on a certain PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Share {
    pub memory_mb: u32,
    pub cpu_cores: u32,
}

/// The parts of a PC that decide what fits.
#[derive(Debug, Clone, Copy)]
pub struct Pc {
    memory_gb: u32,
    cores: u32,
    /// Twice the cores on most PCs, but the BIOS can turn the second ones off.
    threads: u32,
}

impl Pc {
    pub fn this() -> Self {
        // The firmware keeps a part, so 32 GB shows up as about 31.
        let memory_gb = host::memory().map_or(UNKNOWN_MEMORY_GB, |(_, total)| {
            (total as f64 / f64::from(1 << 30) / 2.0).ceil() as u32 * 2
        });
        let threads = check::host_threads();
        Self {
            memory_gb,
            cores: host::processor_cores().unwrap_or(threads / 2).max(1),
            threads,
        }
    }

    /// The strongest preset that leaves enough for Windows and its apps.
    pub fn best(self) -> Preset {
        match self {
            Self {
                memory_gb: 24..,
                cores: 6..,
                ..
            } => Preset::Max,
            Self {
                memory_gb: 16..,
                cores: 4..,
                ..
            } => Preset::Balanced,
            _ => Preset::Light,
        }
    }

    /// Never more than half of the memory and three quarters of the processor,
    /// except that macOS needs 4 GB and two cores to be usable.
    pub fn share(self, preset: Preset) -> Share {
        let most_cores = self.cores.min(self.threads * 3 / 4) / 2 * 2;
        let (memory_gb, cores) = match preset {
            Preset::Light => ((self.memory_gb / 4).min(6), 2),
            Preset::Balanced => (
                (self.memory_gb * 3 / 8).min(16),
                even(self.cores.div_ceil(2)).min(most_cores).min(6),
            ),
            Preset::Max => ((self.memory_gb / 2).min(32), most_cores.min(8)),
        };
        Share {
            memory_mb: (memory_gb * 1024).max(MIN_MEMORY_MB),
            cpu_cores: cores.max(2).min(self.threads),
        }
    }

    /// The preset that the settings match, if any.
    pub fn current(self, config: &Config) -> Option<Preset> {
        let now = Share {
            memory_mb: config.memory_mb,
            cpu_cores: config.cpu_cores,
        };
        // On a small PC, some presets are the same.
        [self.best(), Preset::Light, Preset::Balanced, Preset::Max]
            .into_iter()
            .find(|preset| self.share(*preset) == now)
    }
}

impl Preset {
    pub const ALL: [Self; 3] = [Self::Light, Self::Balanced, Self::Max];

    pub fn name(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Balanced => "Balanced",
            Self::Max => "Max",
        }
    }
}

impl Share {
    pub fn apply(self, config: &mut Config) {
        config.memory_mb = self.memory_mb;
        config.cpu_cores = self.cpu_cores;
    }
}

impl std::fmt::Display for Share {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let memory = f64::from(self.memory_mb) / 1024.0;
        write!(f, "{memory} GB memory, {} cores", self.cpu_cores)
    }
}

/// Mac processors have an even number of cores.
fn even(cores: u32) -> u32 {
    cores.div_ceil(2) * 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shares(memory_gb: u32, cores: u32, threads: u32) -> [(u32, u32); 3] {
        let pc = Pc {
            memory_gb,
            cores,
            threads,
        };
        Preset::ALL
            .map(|preset| pc.share(preset))
            .map(|share| (share.memory_mb / 1024, share.cpu_cores))
    }

    #[test]
    fn fits_the_pc() {
        assert_eq!(shares(8, 2, 4), [(4, 2), (4, 2), (4, 2)]);
        assert_eq!(shares(16, 4, 8), [(4, 2), (6, 2), (8, 4)]);
        assert_eq!(shares(32, 8, 16), [(6, 2), (12, 4), (16, 8)]);
        assert_eq!(shares(32, 8, 8), [(6, 2), (12, 4), (16, 6)]);
        assert_eq!(shares(128, 32, 64), [(6, 2), (16, 6), (32, 8)]);
    }

    #[test]
    fn picks_the_best_one() {
        for (memory_gb, cores, best) in [
            (8, 8, Preset::Light),
            (32, 2, Preset::Light),
            (16, 8, Preset::Balanced),
            (32, 4, Preset::Balanced),
            (32, 6, Preset::Max),
        ] {
            let pc = Pc {
                memory_gb,
                cores,
                threads: cores * 2,
            };
            assert_eq!(pc.best(), best);
        }
    }

    #[test]
    fn works_on_every_pc() {
        for memory_gb in (0..=256).step_by(2) {
            for (cores, threads) in (1..=64).flat_map(|cores| [(cores, cores), (cores, cores * 2)])
            {
                let pc = Pc {
                    memory_gb,
                    cores,
                    threads,
                };
                let all = Preset::ALL.map(|preset| pc.share(preset));
                assert!(all.is_sorted_by_key(|share| share.memory_mb));
                assert!(all.is_sorted_by_key(|share| share.cpu_cores), "{pc:?}");
                for share in all {
                    assert!(share.cpu_cores <= threads);
                    assert!(share.cpu_cores == 1 || share.cpu_cores.is_multiple_of(2));
                    let mut config = Config::default();
                    share.apply(&mut config);
                    config.validate().unwrap();
                    assert!(pc.current(&config).is_some());
                }
            }
        }
        let pc = Pc::this();
        assert!(pc.cores <= pc.threads, "{pc:?}");
        let mut config = Config::default();
        pc.share(pc.best()).apply(&mut config);
        assert_eq!(pc.current(&config), Some(pc.best()));
        config.memory_mb += 1;
        assert_eq!(pc.current(&config), None);
    }
}
