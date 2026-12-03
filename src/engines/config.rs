//! Engine and pool configuration, parsed through `crate::config::Env`.
//!
//! Workers read no configuration: the supervisor passes them what they need.
//! `TMP_DIR` is parsed once, in `config::ServerConfig`.

use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use crate::config::{ConfigError, Env};

/// `DEFAULT_PAPER`, passed to workers as `LC_PAPER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paper {
    A4,
    Letter,
}

impl Paper {
    /// The `LC_PAPER` that gives a worker this paper. LibreOffice reads it
    /// for a document that leaves the paper to the system, such as a sheet
    /// without a page setup.
    pub const fn lc_paper(self) -> &'static str {
        match self {
            Paper::A4 => "en_GB.UTF-8",
            Paper::Letter => "en_US.UTF-8",
        }
    }

    /// The paper of a worker's `LC_PAPER`, as [`Paper::lc_paper`] sets it.
    pub fn from_lc_paper(value: &str) -> Option<Self> {
        [Paper::A4, Paper::Letter]
            .into_iter()
            .find(|paper| paper.lc_paper() == value)
    }

    /// Width and height in twips (1/1440 inch), as `w:pgSz` takes them.
    pub const fn twips(self) -> (u32, u32) {
        match self {
            Paper::A4 => (11906, 16838),
            Paper::Letter => (12240, 15840),
        }
    }
}

impl FromStr for Paper {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "A4" => Ok(Paper::A4),
            "Letter" => Ok(Paper::Letter),
            _ => Err("expected A4 or Letter"),
        }
    }
}

/// `OFFICE_MAX_JOBS` when neither it nor `WORKER_MAX_JOBS` is set. An office
/// worker lived 20 s at 50 jobs in a 120-minute soak test (2026-11-26,
/// `src/engines/README.md`), and its RSS at recycle did not grow with the
/// job count, so 200 cuts the restarts by 4.
/// `OFFICE_MAX_RSS_MB` still recycles a worker that grows.
pub const OFFICE_DEFAULT_MAX_JOBS: u32 = 200;

/// The recycle and kill limits of one pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolLimits {
    /// Replace a worker after this many jobs.
    pub max_jobs: u32,
    /// Replace a worker whose RSS is at least this after a job.
    pub max_rss_mb: u64,
    /// Kill a worker whose RSS passes this during a job.
    pub kill_rss_mb: u64,
}

/// The engine variables of the configuration table in `src/README.md`.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// The office pool's maximum. Default: half of the CPUs, at least 1.
    pub office_workers: usize,
    /// The render pool's maximum. Default: all of the CPUs.
    pub render_workers: usize,
    /// The fewest office workers the pool keeps, 0 to `office_workers`.
    /// Default: `office_workers`, so the pool never shrinks.
    pub office_min_workers: usize,
    /// The fewest render workers the pool keeps, 0 to `render_workers`.
    /// Default: `render_workers`.
    pub render_min_workers: usize,
    /// Retire an idle worker above its pool's minimum after this long.
    pub worker_idle: Duration,
    /// Waiters allowed on the office pool. Default: 2 × `office_workers`.
    pub queue_capacity: usize,
    pub queue_wait: Duration,
    pub worker_max_jobs: u32,
    pub worker_max_rss_mb: u64,
    pub worker_max_age: Duration,
    /// Kill during a job above this RSS.
    pub worker_kill_rss_mb: u64,
    /// The office pool's limits: `OFFICE_MAX_JOBS`, `OFFICE_MAX_RSS_MB` and
    /// `OFFICE_KILL_RSS_MB`, else the shared `WORKER_*` values. The job limit
    /// falls back to [`OFFICE_DEFAULT_MAX_JOBS`] when `WORKER_MAX_JOBS` is
    /// not set either.
    pub office: PoolLimits,
    /// The render pool's limits: `RENDER_MAX_JOBS`, `RENDER_MAX_RSS_MB` and
    /// `RENDER_KILL_RSS_MB`, else the shared `WORKER_*` values.
    pub render: PoolLimits,
    pub lo_program_dir: PathBuf,
    pub lo_profile_template: Option<PathBuf>,
    pub pdfium_lib_dir: PathBuf,
    /// Zero turns poison memory off.
    pub poison_ttl: Duration,
    pub default_paper: Paper,
}

impl EngineConfig {
    /// Parses the engine variables from `env`.
    pub fn from_env(env: &Env) -> Result<Self, ConfigError> {
        let cpus = env.cpus();
        let office_workers = env.positive("OFFICE_WORKERS", (cpus / 2).max(1))?;
        let render_workers = env.positive("RENDER_WORKERS", cpus)?;
        let office_min_workers =
            min_workers(env, "OFFICE_MIN_WORKERS", "OFFICE_WORKERS", office_workers)?;
        let render_min_workers =
            min_workers(env, "RENDER_MIN_WORKERS", "RENDER_WORKERS", render_workers)?;
        let queue_capacity = env.parse("QUEUE_CAPACITY", 2 * office_workers)?;
        // A pool grows only for a lease that waits, and a full queue refuses
        // a lease before it waits. Without a queue, a shrunk office pool
        // would never grow again.
        if queue_capacity == 0 && office_min_workers < office_workers {
            return Err(ConfigError::new(
                "QUEUE_CAPACITY",
                "must be at least 1 when OFFICE_MIN_WORKERS is below OFFICE_WORKERS",
            ));
        }
        let worker_max_jobs = env.positive("WORKER_MAX_JOBS", 50)?;
        let worker_max_rss_mb = env.positive("WORKER_MAX_RSS_MB", 1024)?;
        let worker_kill_rss_mb = env.positive("WORKER_KILL_RSS_MB", 2048)?;
        // The office pool's own default unless WORKER_MAX_JOBS is set.
        let office_jobs = if env.get("WORKER_MAX_JOBS")?.is_some() {
            worker_max_jobs
        } else {
            OFFICE_DEFAULT_MAX_JOBS
        };
        let limits = |names: [&'static str; 3], jobs: u32| -> Result<PoolLimits, ConfigError> {
            let [max_jobs, max_rss, kill_rss] = names;
            Ok(PoolLimits {
                max_jobs: env.positive(max_jobs, jobs)?,
                max_rss_mb: env.positive(max_rss, worker_max_rss_mb)?,
                kill_rss_mb: env.positive(kill_rss, worker_kill_rss_mb)?,
            })
        };
        Ok(Self {
            office: limits(
                ["OFFICE_MAX_JOBS", "OFFICE_MAX_RSS_MB", "OFFICE_KILL_RSS_MB"],
                office_jobs,
            )?,
            render: limits(
                ["RENDER_MAX_JOBS", "RENDER_MAX_RSS_MB", "RENDER_KILL_RSS_MB"],
                worker_max_jobs,
            )?,
            office_workers,
            render_workers,
            office_min_workers,
            render_min_workers,
            worker_idle: env.positive_seconds("WORKER_IDLE_SECONDS", 300)?,
            queue_capacity,
            queue_wait: env.seconds("QUEUE_WAIT_SECONDS", 10)?,
            worker_max_jobs,
            worker_max_rss_mb,
            worker_max_age: env.positive_seconds("WORKER_MAX_AGE_SECONDS", 3600)?,
            worker_kill_rss_mb,
            lo_program_dir: env.path("LO_PROGRAM_DIR", "/opt/libreoffice/program")?,
            lo_profile_template: env.get("LO_PROFILE_TEMPLATE")?.map(PathBuf::from),
            pdfium_lib_dir: env.path("PDFIUM_LIB_DIR", "/opt/pdfium/lib")?,
            poison_ttl: env.seconds("POISON_TTL_SECONDS", 600)?,
            default_paper: env.parse("DEFAULT_PAPER", Paper::A4)?,
        })
    }
}

/// A pool's minimum `name`: 0 to the maximum `max` (`max_name`), and `max`
/// when unset.
fn min_workers(
    env: &Env,
    name: &'static str,
    max_name: &str,
    max: usize,
) -> Result<usize, ConfigError> {
    let min = env.parse(name, max)?;
    if min > max {
        return Err(ConfigError::new(
            name,
            format!("must be at most {max_name} ({max}), got {min}"),
        ));
    }
    Ok(min)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engines(pairs: &[(&str, &str)]) -> EngineConfig {
        EngineConfig::from_env(&Env::from_pairs(pairs.iter().copied(), 2)).unwrap()
    }

    #[test]
    fn each_pool_falls_back_to_the_shared_limits() {
        let e = engines(&[
            ("WORKER_KILL_RSS_MB", "1536"),
            ("WORKER_MAX_RSS_MB", "1024"),
            ("WORKER_MAX_JOBS", "40"),
        ]);
        for limits in [e.office, e.render] {
            assert_eq!(limits.kill_rss_mb, 1536);
            assert_eq!(limits.max_rss_mb, 1024);
            assert_eq!(limits.max_jobs, 40);
        }
    }

    #[test]
    fn the_office_pool_defaults_to_200_jobs_and_the_render_pool_to_50() {
        let e = engines(&[]);
        assert_eq!((e.office.max_jobs, e.render.max_jobs), (200, 50));
        // An explicit shared value applies to both pools.
        let e = engines(&[("WORKER_MAX_JOBS", "40")]);
        assert_eq!((e.office.max_jobs, e.render.max_jobs), (40, 40));
        let e = engines(&[("WORKER_MAX_JOBS", "40"), ("OFFICE_MAX_JOBS", "300")]);
        assert_eq!((e.office.max_jobs, e.render.max_jobs), (300, 40));
    }

    #[test]
    fn each_pool_takes_its_own_limits() {
        let e = engines(&[
            ("OFFICE_KILL_RSS_MB", "1280"),
            ("OFFICE_MAX_RSS_MB", "960"),
            ("RENDER_KILL_RSS_MB", "256"),
            ("RENDER_MAX_RSS_MB", "192"),
            ("OFFICE_MAX_JOBS", "200"),
        ]);
        assert_eq!((e.office.max_jobs, e.render.max_jobs), (200, 50));
        assert_eq!((e.office.kill_rss_mb, e.office.max_rss_mb), (1280, 960));
        assert_eq!((e.render.kill_rss_mb, e.render.max_rss_mb), (256, 192));
        assert!(
            EngineConfig::from_env(&Env::from_pairs([("RENDER_KILL_RSS_MB", "0")], 2)).is_err(),
            "a limit of 0 is refused"
        );
    }

    fn refused(pairs: &[(&str, &str)]) -> String {
        EngineConfig::from_env(&Env::from_pairs(pairs.iter().copied(), 4))
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn each_minimum_defaults_to_its_maximum() {
        let e = engines(&[("OFFICE_WORKERS", "3"), ("RENDER_WORKERS", "5")]);
        assert_eq!((e.office_min_workers, e.render_min_workers), (3, 5));
        assert_eq!(e.worker_idle, Duration::from_secs(300));
    }

    #[test]
    fn a_minimum_may_be_zero_but_not_above_its_maximum() {
        let e = engines(&[("OFFICE_MIN_WORKERS", "0"), ("RENDER_MIN_WORKERS", "0")]);
        assert_eq!((e.office_min_workers, e.render_min_workers), (0, 0));
        let err = refused(&[("OFFICE_WORKERS", "2"), ("OFFICE_MIN_WORKERS", "3")]);
        assert!(err.contains("OFFICE_MIN_WORKERS"), "{err}");
        assert!(err.contains("OFFICE_WORKERS (2)"), "{err}");
        let err = refused(&[("RENDER_WORKERS", "2"), ("RENDER_MIN_WORKERS", "3")]);
        assert!(err.contains("RENDER_MIN_WORKERS"), "{err}");
    }

    #[test]
    fn a_zero_queue_is_refused_only_for_a_shrinking_office_pool() {
        let err = refused(&[
            ("OFFICE_WORKERS", "2"),
            ("OFFICE_MIN_WORKERS", "1"),
            ("QUEUE_CAPACITY", "0"),
        ]);
        assert!(err.contains("QUEUE_CAPACITY"), "{err}");
        let e = engines(&[("OFFICE_WORKERS", "2"), ("QUEUE_CAPACITY", "0")]);
        assert_eq!(e.queue_capacity, 0);
        // The render queue is fixed at twice the maximum, never 0.
        let e = engines(&[("RENDER_MIN_WORKERS", "0"), ("QUEUE_CAPACITY", "0")]);
        assert_eq!(e.render_min_workers, 0);
    }

    #[test]
    fn an_idle_time_of_zero_is_refused() {
        let err = refused(&[("WORKER_IDLE_SECONDS", "0")]);
        assert!(err.contains("WORKER_IDLE_SECONDS"), "{err}");
        assert_eq!(
            engines(&[("WORKER_IDLE_SECONDS", "30")]).worker_idle,
            Duration::from_secs(30)
        );
    }
}
