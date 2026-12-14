use std::sync::atomic::{AtomicU32, Ordering};

const SCALE: u32 = 1_000_000;

pub(crate) const VOXEL_STEP: usize = 65_536;

const EMIT_END: u32 = 999_000;
const LOAD_BUILD: u32 = 342_000;
const GENERATE_END: u32 = 829_000;
const GENERATE_BUILD: u32 = 830_000;

#[derive(Debug, Default)]
pub struct Progress {
    generate: bool,
    millionths: AtomicU32,
}

impl Progress {
    pub const fn load_path() -> Self {
        Self {
            generate: false,
            millionths: AtomicU32::new(0),
        }
    }

    pub const fn generate_path() -> Self {
        Self {
            generate: true,
            millionths: AtomicU32::new(0),
        }
    }

    const fn build_share(&self) -> u32 {
        if self.generate {
            GENERATE_BUILD
        } else {
            LOAD_BUILD
        }
    }

    pub(crate) fn count_generated(&self, total: usize, done: usize) {
        let end = GENERATE_END;
        let filled = (done.min(total) as u64)
            .saturating_mul(u64::from(end))
            .div_ceil(total.max(1) as u64);

        self.publish(u32::try_from(filled).unwrap_or(end));
    }

    pub(crate) fn end_read(&self) {
        self.publish(21_000);
    }

    pub(crate) fn end_parse(&self) {
        self.publish(129_000);
    }

    pub(crate) fn end_build(&self) {
        self.publish(self.build_share());
    }

    pub(crate) fn end_generate(&self) {
        self.publish(GENERATE_END);
    }

    pub(crate) fn start_emit(&self) {
        self.publish(self.build_share());
    }

    pub(crate) fn end_emit(&self) {
        self.publish(EMIT_END);
    }

    pub(crate) fn count_voxel(&self, total: usize, done: usize) {
        if !done.is_multiple_of(VOXEL_STEP) {
            return;
        }

        let span = u64::from(EMIT_END - self.build_share());
        let walked = (done.min(total) as u64)
            .saturating_mul(span)
            .div_ceil(total.max(1) as u64);
        let millionths = self
            .build_share()
            .saturating_add(u32::try_from(walked).unwrap_or(EMIT_END));

        self.publish(millionths);
    }

    pub fn load(&self) -> f64 {
        f64::from(self.millionths.load(Ordering::Acquire)) / f64::from(SCALE)
    }

    fn publish(&self, millionths: u32) {
        assert!(
            millionths >= self.millionths.load(Ordering::Relaxed),
            "progress went backwards"
        );

        self.millionths.store(millionths, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_load_has_got_nowhere() {
        assert!(Progress::load_path().load().abs() < f64::EPSILON);
    }

    #[test]
    fn a_stage_boundary_advances_the_counter_to_its_share() {
        let progress = Progress::load_path();

        progress.end_read();
        progress.end_parse();
        progress.end_build();

        assert!((progress.load() - f64::from(LOAD_BUILD) / f64::from(SCALE)).abs() < 1e-6);
    }

    #[test]
    fn emit_progress_is_monotonic_and_stops_short_of_the_top() {
        const TOTAL: usize = 1_000_000;

        let progress = Progress::load_path();

        progress.end_read();
        progress.end_parse();
        progress.end_build();
        progress.start_emit();

        let mut previous = progress.load();

        for done in (VOXEL_STEP..=TOTAL).step_by(VOXEL_STEP) {
            progress.count_voxel(TOTAL, done);

            let current = progress.load();

            assert!(current >= previous, "progress went backwards at {done}");

            previous = current;
        }

        progress.end_emit();

        assert!(
            progress.load() < 1.0,
            "the walk does not reach the top; the frame that carries it does"
        );

        progress.publish(SCALE);

        assert!((progress.load() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn the_end_of_the_job_reaches_the_top() {
        let progress = Progress::load_path();
        progress.start_emit();

        progress.publish(SCALE);

        assert!((progress.load() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn the_emit_stage_reports_between_its_ends() {
        let progress = Progress::load_path();
        progress.end_read();
        progress.end_parse();
        progress.end_build();
        progress.start_emit();

        let start = progress.load();

        progress.count_voxel(VOXEL_STEP * 2, VOXEL_STEP);

        assert!(progress.load() > start);
        assert!(progress.load() <= f64::from(EMIT_END) / f64::from(SCALE));
    }

    #[test]
    fn the_walk_reports_only_on_its_step() {
        let progress = Progress::load_path();
        progress.start_emit();

        progress.count_voxel(VOXEL_STEP * 2, 1);

        assert!((progress.load() - f64::from(LOAD_BUILD) / f64::from(SCALE)).abs() < 1e-6);
    }

    #[test]
    fn the_generation_path_advances_through_generate_build_and_emit() {
        let progress = Progress::generate_path();

        progress.end_generate();

        assert!(
            (progress.load() - 0.829).abs() < 1e-6,
            "generate ends at its measured share"
        );

        progress.end_build();

        assert!((progress.load() - 0.830).abs() < 1e-6);

        progress.start_emit();
        progress.count_voxel(VOXEL_STEP * 2, VOXEL_STEP);

        assert!(progress.load() > 0.830);
        assert!(progress.load() <= f64::from(EMIT_END) / f64::from(SCALE));

        progress.end_emit();
        progress.publish(SCALE);

        assert!((progress.load() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn the_generation_fill_reports_monotonically_through_its_span() {
        let progress = Progress::generate_path();
        let mut previous = progress.load();

        for done in [1usize, 2, 3, 4, 5] {
            progress.count_generated(5, done);

            let current = progress.load();

            assert!(current >= previous, "generate progress went backwards");
            assert!(
                current <= 0.829 + 1e-6,
                "the fill stays below the generate endpoint"
            );

            previous = current;
        }

        progress.end_generate();

        assert!((progress.load() - 0.829).abs() < 1e-6);
    }
}
