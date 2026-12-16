use std::time::{Duration, Instant};

use atlas_rt::render::{
    embedded::WrapTimes,
    pipeline::{DEFAULT_FOV, FrameInput},
};

use crate::app::{
    capture::{self, Prepared},
    launch::{BenchmarkRequest, Launch},
};

const WARMUP_FRAMES: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameStats {
    mean: Duration,
    p95: Duration,
    fps: f64,
}

impl FrameStats {
    fn from(samples: &[Duration]) -> Option<Self> {
        let count = samples.len();
        let total: Duration = samples.iter().copied().sum();

        if total.is_zero() {
            return None;
        }

        let count_u32 = u32::try_from(count).ok()?;
        let mut sorted = samples.to_vec();

        sorted.sort_unstable();

        let rank = count.saturating_mul(95).div_ceil(100).saturating_sub(1);
        let p95 = *sorted.get(rank)?;

        Some(Self {
            mean: total / count_u32,
            p95,
            fps: f64::from(count_u32) / total.as_secs_f64(),
        })
    }
}

pub fn run(launch: &Launch, request: &BenchmarkRequest) -> anyhow::Result<()> {
    let Prepared {
        gpu,
        mut pipeline,
        view,
        delta_time,
    } = capture::prepare(launch, request.extent, request.ticks, request.camera)?;
    let input = FrameInput {
        view,
        extent: request.extent,
        fov: DEFAULT_FOV,
        resized: false,
        render_mode: launch.render_mode,
        delta_time,
        overlay: None,
    };
    let warmup = usize::try_from(WARMUP_FRAMES)?;
    let measured = usize::try_from(request.frames)?;
    let mut samples = Vec::with_capacity(measured);

    for frame in 0..warmup.saturating_add(measured) {
        let started = Instant::now();
        let published = pipeline.run_frame(&gpu, &input, &WrapTimes::default())?;
        gpu.resources.flight(gpu.graphics_flight_id).wait_idle()?;
        let elapsed = started.elapsed();

        if frame >= warmup && published.is_some() {
            samples.push(elapsed);
        }
    }

    let Some(stats) = FrameStats::from(&samples) else {
        anyhow::bail!("the benchmark published no frames");
    };

    println!(
        "atlas benchmark: headless, mode {}, ao {}, {}x{}, {} measured frames after {warmup} warmup",
        launch.render_mode.name(),
        launch.ao_samples,
        request.extent[0],
        request.extent[1],
        samples.len(),
    );
    if let Some([eye, target]) = request.camera {
        println!(
            "atlas benchmark: camera {:.3},{:.3},{:.3} -> {:.3},{:.3},{:.3}",
            eye.x, eye.y, eye.z, target.x, target.y, target.z
        );
    }
    println!(
        "atlas benchmark: mean {:.3} ms/frame ({:.1} fps), p95 {:.3} ms/frame",
        stats.mean.as_secs_f64() * 1000.0,
        stats.fps,
        stats.p95.as_secs_f64() * 1000.0,
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::FrameStats;
    use std::time::Duration;

    #[test]
    fn the_stats_report_mean_p95_and_fps() {
        let samples: Vec<Duration> = (1..=20).map(Duration::from_millis).collect();
        let stats = FrameStats::from(&samples);

        assert_eq!(
            stats.map(|stats| (stats.mean, stats.p95)),
            Some((Duration::from_micros(10_500), Duration::from_millis(19)))
        );

        let fps = stats.map_or(0.0, |stats| stats.fps);

        assert!((fps - 20.0 / 0.210).abs() < 1.0e-9, "{fps}");
    }

    #[test]
    fn no_samples_have_no_stats() {
        assert_eq!(FrameStats::from(&[]), None);
        assert_eq!(
            FrameStats::from(&[Duration::ZERO, Duration::ZERO]),
            None,
            "zero time has no frame rate"
        );
    }
}
