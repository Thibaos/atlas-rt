use std::{
    sync::{Arc, Mutex, MutexGuard, mpsc},
    thread::spawn,
};

use crate::host::display_gate::DisplayGate;
use crate::world::{budget::cell_budget, generation::GenerationParams, load::progress::Progress};

use super::supply::{self, SuppliedWorld, WorldSource};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Empty,
    Loading,
    Ready,
    Failed,
}

impl Status {
    pub const fn name(self) -> &'static str {
        ["empty", "loading", "ready", "failed"][self as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finished {
    Loaded,
    Cleared,
    Failed,
}

type JobResult = Result<Option<Box<SuppliedWorld>>, anyhow::Error>;

struct Job {
    state: State,
    display: DisplayGate,
    residency: Option<u64>,
    progress: Arc<Progress>,
    result: Option<mpsc::Receiver<JobResult>>,
}

enum State {
    Empty,
    Ready,
    Failed(String),
    Running(bool),
    HoldingWorld(Box<SuppliedWorld>),
    Submitted(bool),
}

#[derive(Debug)]
pub enum Refusal {
    Busy,
}

pub struct WorldUpdateJob {
    job: Mutex<Job>,
}

impl WorldUpdateJob {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            job: Mutex::new(Job {
                state: State::Empty,
                display: DisplayGate::new(),
                residency: None,
                progress: Arc::new(Progress::load_path()),
                result: None,
            }),
        }
    }

    pub fn status(&self) -> Status {
        match lock(&self.job).state {
            State::Empty => Status::Empty,
            State::Ready => Status::Ready,
            State::Failed(_) => Status::Failed,
            State::Running(_) | State::HoldingWorld(_) | State::Submitted(_) => Status::Loading,
        }
    }

    pub fn progress(&self) -> f64 {
        if self.status() == Status::Loading {
            lock(&self.job).progress.load()
        } else {
            1.0
        }
    }

    pub fn error(&self) -> Option<String> {
        match &lock(&self.job).state {
            State::Failed(reason) => Some(reason.clone()),
            State::Empty
            | State::Ready
            | State::Running(_)
            | State::HoldingWorld(_)
            | State::Submitted(_) => None,
        }
    }

    pub fn no_world(&mut self) {
        lock(&self.job).state = State::Empty;
    }

    pub fn load(&mut self, source: WorldSource, version: u64) -> Result<(), Refusal> {
        let budget = cell_budget();

        self.start(version, false, Progress::load_path(), move |progress| {
            supply::load(&source, budget, progress).map(|supplied| Some(Box::new(supplied)))
        })
    }

    pub fn clear(&mut self, version: u64) -> Result<(), Refusal> {
        self.start(version, true, Progress::load_path(), |_| Ok(None))
    }

    pub fn generate(&mut self, params: GenerationParams, version: u64) -> Result<(), Refusal> {
        self.start(version, false, Progress::generate_path(), move |progress| {
            supply::generate(params, progress).map(|supplied| Some(Box::new(supplied)))
        })
    }

    pub fn sand_ball(&mut self, version: u64) -> Result<(), Refusal> {
        self.start(version, false, Progress::generate_path(), |progress| {
            supply::sand_ball(progress).map(|supplied| Some(Box::new(supplied)))
        })
    }

    fn busy(&self) -> bool {
        self.status() == Status::Loading
    }

    fn start<F>(
        &mut self,
        version: u64,
        outcome: bool,
        progress: Progress,
        work: F,
    ) -> Result<(), Refusal>
    where
        F: FnOnce(&Progress) -> JobResult + Send + 'static,
    {
        if self.busy() {
            return Err(Refusal::Busy);
        }

        let progress = Arc::new(progress);
        let (sender, receiver) = mpsc::channel();
        let worker_progress = Arc::clone(&progress);

        {
            let mut job = lock(&self.job);

            job.state = State::Running(outcome);
            job.display.arm(version);
            job.residency = None;
            job.progress = progress;
            job.result = Some(receiver);
        }

        drop(spawn(move || {
            drop(sender.send(work(&worker_progress)));
        }));

        Ok(())
    }

    pub fn poll(&mut self) -> Option<Finished> {
        let mut job = lock(&self.job);

        if !matches!(job.state, State::Running(_)) {
            return None;
        }

        let result = {
            match job.result.as_ref()?.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::Error::msg(
                    "the loading thread died without a result",
                )),
            }
        };
        job.result = None;

        match result {
            Ok(Some(loaded)) => {
                job.state = State::HoldingWorld(loaded);
                Some(Finished::Loaded)
            }
            Ok(None) => {
                job.state = State::Submitted(true);
                Some(Finished::Cleared)
            }
            Err(error) => {
                job.state = State::Failed(format!("{error:#}"));
                Some(Finished::Failed)
            }
        }
    }

    pub fn resident(&self, generation: u64) -> bool {
        lock(&self.job)
            .residency
            .is_some_and(|needed| generation >= needed)
    }

    pub fn admitted(&self, version: u64) -> bool {
        lock(&self.job).display.admitted(version)
    }

    pub fn admits(&self, version: u64) -> bool {
        lock(&self.job).display.admits(version)
    }

    pub fn holding(&self) -> bool {
        matches!(
            lock(&self.job).state,
            State::HoldingWorld(_) | State::Submitted(_)
        )
    }

    pub fn arrive(&self) {
        let mut job = lock(&self.job);
        let ready = match &job.state {
            State::HoldingWorld(_) | State::Running(false) | State::Submitted(false) => true,
            State::Running(true) | State::Submitted(true) => false,
            State::Empty | State::Ready | State::Failed(_) => return,
        };

        job.state = if ready { State::Ready } else { State::Empty };
    }

    pub fn taken(&self) {
        let mut job = lock(&self.job);
        let outcome = match &job.state {
            State::Running(outcome) | State::Submitted(outcome) => *outcome,
            State::HoldingWorld(_) => false,
            State::Empty | State::Ready | State::Failed(_) => return,
        };

        job.state = State::Submitted(outcome);
    }

    pub fn take_loaded(&self) -> Option<SuppliedWorld> {
        let mut job = lock(&self.job);

        match std::mem::replace(&mut job.state, State::Submitted(false)) {
            State::HoldingWorld(loaded) => Some(*loaded),
            state @ (State::Empty
            | State::Ready
            | State::Failed(_)
            | State::Running(_)
            | State::Submitted(_)) => {
                job.state = state;
                None
            }
        }
    }

    pub fn record(&self, generation: u64) {
        lock(&self.job).residency = Some(generation);
    }

    pub fn fail(&mut self, reason: String) {
        let mut job = lock(&self.job);

        job.result = None;
        job.state = State::Failed(reason);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use glam::{IVec3, Vec4};

    use super::*;
    use crate::world::{
        diff::snapshot::{MicroChunkSnapshot, emit_snapshots},
        palette::get_palette,
        vocabulary::Vocabulary,
        vox::open_bytes,
    };

    fn matl_paletted_world() -> Vec<u8> {
        fn chunk(id: [u8; 4], content: &[u8], children: &[u8]) -> Vec<u8> {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&id);
            bytes.extend_from_slice(
                &i32::try_from(content.len())
                    .unwrap_or(i32::MAX)
                    .to_le_bytes(),
            );
            bytes.extend_from_slice(
                &i32::try_from(children.len())
                    .unwrap_or(i32::MAX)
                    .to_le_bytes(),
            );
            bytes.extend_from_slice(content);
            bytes.extend_from_slice(children);
            bytes
        }

        let mut rgba = [0u8; 1024];

        if let Some(slot) = rgba.get_mut(24..28) {
            slot.copy_from_slice(&[200, 100, 50, 128]);
        }

        let size = chunk(*b"SIZE", &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0], &[]);
        let voxel = chunk(*b"XYZI", &[1, 0, 0, 0, 0, 0, 0, 7], &[]);
        let palette = chunk(*b"RGBA", &rgba, &[]);
        let mut material = 7u32.to_le_bytes().to_vec();
        material.extend_from_slice(&1u32.to_le_bytes());
        material.extend_from_slice(&6u32.to_le_bytes());
        material.extend_from_slice(b"_alpha");
        material.extend_from_slice(&3u32.to_le_bytes());
        material.extend_from_slice(b"0.5");
        let material = chunk(*b"MATL", &material, &[]);
        let main = chunk(*b"MAIN", &[], &[size, voxel, palette, material].concat());

        let mut bytes = b"VOX ".to_vec();
        bytes.extend_from_slice(&150u32.to_le_bytes());
        bytes.extend_from_slice(&main);
        bytes
    }

    fn source(bytes: Vec<u8>) -> WorldSource {
        WorldSource::bytes("in-memory world", bytes)
    }

    fn poll_until(job: &mut WorldUpdateJob) -> Finished {
        let deadline = Instant::now() + Duration::from_secs(5);

        loop {
            if let Some(finished) = job.poll() {
                return finished;
            }

            assert!(
                Instant::now() < deadline,
                "the job did not settle within five seconds"
            );

            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn one_voxel_world() -> Vec<u8> {
        paletted_world(&[0u8; 1024])
    }

    fn paletted_world(palette: &[u8]) -> Vec<u8> {
        fn chunk(id: [u8; 4], content: &[u8], children: &[u8]) -> Vec<u8> {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&id);
            bytes.extend_from_slice(
                &i32::try_from(content.len())
                    .unwrap_or(i32::MAX)
                    .to_le_bytes(),
            );
            bytes.extend_from_slice(
                &i32::try_from(children.len())
                    .unwrap_or(i32::MAX)
                    .to_le_bytes(),
            );
            bytes.extend_from_slice(content);
            bytes.extend_from_slice(children);

            bytes
        }

        let size = chunk(*b"SIZE", &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0], &[]);
        let voxel = chunk(*b"XYZI", &[1, 0, 0, 0, 0, 0, 0, 7], &[]);
        let palette = chunk(*b"RGBA", palette, &[]);
        let main = chunk(*b"MAIN", &[], &[size, voxel, palette].concat());

        let mut bytes = b"VOX ".to_vec();
        bytes.extend_from_slice(&150u32.to_le_bytes());
        bytes.extend_from_slice(&main);

        bytes
    }

    #[test]
    fn a_job_starts_with_no_world_and_nothing_in_flight() {
        let job = WorldUpdateJob::new();

        assert_eq!(job.status(), Status::Empty);
        assert!(job.error().is_none());
    }

    #[test]
    fn an_accepted_load_reports_loading_before_it_finishes() {
        let mut job = WorldUpdateJob::new();

        assert!(job.load(source(one_voxel_world()), 0).is_ok());
        assert_eq!(job.status(), Status::Loading);
    }

    #[test]
    fn a_second_request_while_one_is_in_flight_is_refused() {
        let mut job = WorldUpdateJob::new();

        job.load(source(one_voxel_world()), 0).unwrap();

        assert!(matches!(
            job.load(source(one_voxel_world()), 0),
            Err(Refusal::Busy)
        ));
        assert!(matches!(job.clear(0), Err(Refusal::Busy)));
        assert_eq!(
            job.status(),
            Status::Loading,
            "a refused request changes nothing"
        );
    }

    #[test]
    fn a_load_while_a_clear_is_in_flight_is_refused() {
        let mut job = WorldUpdateJob::new();

        job.clear(0).unwrap();

        assert!(matches!(
            job.load(source(one_voxel_world()), 0),
            Err(Refusal::Busy)
        ));
    }

    #[test]
    fn a_finished_load_hands_its_work_over_once() {
        let mut job = WorldUpdateJob::new();

        job.load(source(one_voxel_world()), 4).unwrap();

        assert_eq!(
            poll_until(&mut job),
            Finished::Loaded,
            "the background work is done"
        );
        assert_eq!(
            job.status(),
            Status::Loading,
            "still loading until a frame carries it"
        );

        let Some(loaded) = job.take_loaded() else {
            panic!("the finished load must yield its snapshots");
        };

        assert!(
            !loaded.snapshots.is_empty(),
            "the one voxel world emits one micro chunk"
        );
        assert!(job.take_loaded().is_none(), "the work is handed over once");
        assert_eq!(
            job.status(),
            Status::Loading,
            "handing the work over is not the world being resident"
        );
    }

    #[test]
    fn a_finished_load_hands_over_the_world_that_emitted_its_snapshots() {
        let mut job = WorldUpdateJob::new();

        job.load(source(one_voxel_world()), 0).unwrap();
        assert_eq!(poll_until(&mut job), Finished::Loaded);

        let Some(loaded) = job.take_loaded() else {
            panic!("the finished load must yield its world");
        };

        let occupied: usize = loaded.snapshots.iter().map(|s| s.occupied_count()).sum();

        assert_eq!(loaded.world.voxel_count(), occupied);
        assert_eq!(
            emit_snapshots(&loaded.world).unwrap(),
            loaded.snapshots,
            "the snapshots are emission of the world they arrive with"
        );
    }

    #[test]
    fn a_finished_load_hands_over_the_palette_that_colours_its_snapshots() {
        let mut job = WorldUpdateJob::new();

        let mut rgba = [0u8; 1024];
        let (entries, _) = rgba.as_chunks_mut::<4>();

        for (entry, slot) in entries.iter_mut().enumerate() {
            slot.copy_from_slice(&[(entry & 0xFF) as u8, 1, 2, 3]);
        }

        job.load(source(paletted_world(&rgba)), 0).unwrap();
        assert_eq!(poll_until(&mut job), Finished::Loaded);

        let Some(loaded) = job.take_loaded() else {
            panic!("the finished load must yield its snapshots");
        };

        assert!(
            !loaded.snapshots.is_empty(),
            "the palette has to arrive with the content it colours"
        );

        for (entry, color) in loaded.palette.iter().enumerate().skip(1) {
            let expected = (entry & 0xFF) as f32 / 255.0;

            assert!(
                (color.x - expected).abs() < 1.0e-6 && color.y > 0.0,
                "entry {entry} does not carry its own colour"
            );
        }
    }

    #[test]
    fn a_finished_load_hands_over_the_effective_palette() {
        let mut job = WorldUpdateJob::new();

        job.load(source(matl_paletted_world()), 0)
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(poll_until(&mut job), Finished::Loaded);

        let loaded = job
            .take_loaded()
            .unwrap_or_else(|| panic!("the load must hand over its palette"));
        let color = loaded
            .palette
            .get(6)
            .unwrap_or_else(|| panic!("palette slot 6 must exist"));

        assert!((color.w - ((128.0_f32 / 255.0_f32).mul_add(0.5, 0.0))).abs() < 1.0e-6);
    }

    #[test]
    fn a_duplicate_matl_world_fails_before_it_becomes_ready() {
        let mut job = WorldUpdateJob::new();
        let bytes = std::fs::read("assets/test/matl-alpha-duplicate.vox")
            .unwrap_or_else(|error| panic!("could not read duplicate fixture: {error}"));

        job.load(source(bytes), 0)
            .unwrap_or_else(|error| panic!("{error:?}"));

        assert_eq!(poll_until(&mut job), Finished::Failed);
        assert!(
            job.error()
                .is_some_and(|error| error.contains("duplicate MATL id")),
            "the load error names the duplicate material"
        );
    }

    #[test]
    fn a_palette_carries_the_alpha_the_file_wrote_at_every_slot() {
        let mut rgba = [0u8; 1024];
        let (entries, _) = rgba.as_chunks_mut::<4>();

        for (entry, slot) in entries.iter_mut().enumerate() {
            let byte = (entry & 0xFF) as u8;
            slot.copy_from_slice(&[byte, 1, 2, byte]);
        }

        let bytes = paletted_world(&rgba);
        let Ok(voxel_data) = open_bytes(&bytes) else {
            panic!("the paletted world must parse");
        };
        let palette = get_palette(&voxel_data);

        for slot in [0usize, 128, 255] {
            let expected = (slot & 0xFF) as f32 / 255.0;
            let Some(color) = palette.get(slot) else {
                panic!("the palette holds 256 slots");
            };

            assert!(
                (color.w - expected).abs() < 1.0e-6,
                "slot {slot} does not carry the alpha the file wrote"
            );
        }
    }

    #[test]
    fn a_malformed_world_fails_without_killing_the_thread() {
        let mut job = WorldUpdateJob::new();

        job.load(source(vec![0xde, 0xad, 0xbe, 0xef]), 0).unwrap();

        assert_eq!(poll_until(&mut job), Finished::Failed);
        assert_eq!(job.status(), Status::Failed);
        assert!(job.error().is_some(), "the failure carries a reason");
        assert!(job.take_loaded().is_none(), "no world came out of it");

        job.load(source(one_voxel_world()), 0).unwrap();

        assert_eq!(
            poll_until(&mut job),
            Finished::Loaded,
            "the next job runs on a live thread"
        );
    }

    #[test]
    fn a_load_past_the_budget_fails_and_the_next_job_runs() {
        let mut job = WorldUpdateJob::new();

        let budget = crate::world::budget::set_cell_budget(0);

        job.load(source(one_voxel_world()), 0).unwrap();

        assert_eq!(poll_until(&mut job), Finished::Failed);
        assert_eq!(job.status(), Status::Failed);
        assert!(
            job.error()
                .is_some_and(|error| error.contains("needs 1 cells")),
            "the failure names the refused cell count"
        );
        assert!(job.take_loaded().is_none(), "no world came out of it");

        drop(budget);

        job.load(source(one_voxel_world()), 0).unwrap();

        assert_eq!(
            poll_until(&mut job),
            Finished::Loaded,
            "the next job runs on a live thread"
        );
    }

    #[test]
    fn a_clear_reaches_the_empty_state_on_the_frame_that_carries_it() {
        let mut job = WorldUpdateJob::new();

        job.clear(0).unwrap();

        assert_eq!(poll_until(&mut job), Finished::Cleared);
        assert_eq!(
            job.status(),
            Status::Loading,
            "computed is not carried: the renderer still holds the old world"
        );
        assert!(job.holding(), "a submitted clear is still in flight");

        job.arrive();

        assert_eq!(job.status(), Status::Empty);
    }

    #[test]
    fn only_the_generation_the_batch_landed_in_is_resident() {
        let job = WorldUpdateJob::new();

        job.record(9);

        assert!(!job.resident(8), "the frame predates the batch");
        assert!(job.resident(9));
        assert!(job.resident(10));
    }

    #[test]
    fn only_the_first_admissible_frame_reports_a_completion() {
        let mut job = WorldUpdateJob::new();
        job.load(source(one_voxel_world()), 7).unwrap();
        poll_until(&mut job);

        assert!(!job.admitted(7), "the outgoing content stays out");
        assert!(job.admitted(8));
        assert!(!job.admitted(9), "a later frame is not a second completion");
    }

    #[test]
    fn admits_is_a_pure_query() {
        let mut job = WorldUpdateJob::new();
        job.load(source(one_voxel_world()), 7).unwrap();

        assert!(!job.admits(7));
        assert!(job.admits(8));
        assert!(job.admits(8));
        assert!(job.admitted(8));
        assert!(!job.admitted(8));
        assert!(job.admits(8));
    }

    #[test]
    fn a_load_whose_batch_was_submitted_is_still_in_flight() {
        let mut job = WorldUpdateJob::new();
        job.load(source(one_voxel_world()), 0).unwrap();
        assert_eq!(poll_until(&mut job), Finished::Loaded);

        job.take_loaded();
        job.taken();

        assert_eq!(
            job.status(),
            Status::Loading,
            "the carrying frame has not been admitted"
        );
        assert!(
            matches!(job.load(source(one_voxel_world()), 0), Err(Refusal::Busy)),
            "a job between submitting its batch and having it carried is in flight"
        );
        assert_eq!(job.status(), Status::Loading, "the refusal changed nothing");
    }

    #[test]
    fn a_job_reports_how_far_its_load_has_got() {
        let mut job = WorldUpdateJob::new();
        job.load(source(one_voxel_world()), 0).unwrap();

        assert!(
            job.progress().abs() < f64::EPSILON,
            "a fresh job has got nowhere"
        );

        assert_eq!(poll_until(&mut job), Finished::Loaded);

        assert!(
            job.progress() < 1.0,
            "the background work being done is not the world being resident"
        );

        job.arrive();

        assert!(
            (job.progress() - 1.0).abs() < f64::EPSILON,
            "the job is done once the frame that carries it is admitted"
        );
        assert!(
            !job.holding(),
            "a settled job is not holding, so the next request is not refused"
        );
    }

    #[test]
    fn a_settled_load_whose_work_is_untaken_is_still_in_flight() {
        let mut job = WorldUpdateJob::new();
        job.load(source(one_voxel_world()), 0).unwrap();
        assert_eq!(poll_until(&mut job), Finished::Loaded);

        assert!(matches!(
            job.load(source(one_voxel_world()), 0),
            Err(Refusal::Busy)
        ));
        assert_eq!(job.status(), Status::Loading);
    }

    #[test]
    fn a_clear_reaches_full_progress_when_it_is_carried() {
        let mut job = WorldUpdateJob::new();
        job.clear(0).unwrap();

        assert_eq!(poll_until(&mut job), Finished::Cleared);
        assert!(job.progress() < 1.0, "the clear is not carried yet");

        job.arrive();

        assert_eq!(job.status(), Status::Empty);
        assert!((job.progress() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn a_failed_load_still_reaches_full_progress() {
        let mut job = WorldUpdateJob::new();
        job.load(source(vec![0xde, 0xad]), 0).unwrap();

        assert_eq!(poll_until(&mut job), Finished::Failed);
        assert_eq!(job.status(), Status::Failed);
        assert!(
            (job.progress() - 1.0).abs() < f64::EPSILON,
            "the loading bar is done either way"
        );
    }

    const fn small() -> GenerationParams {
        GenerationParams::new(0x5EED, IVec3::splat(64))
    }

    #[test]
    fn an_accepted_generation_reports_loading_before_it_finishes() {
        let mut job = WorldUpdateJob::new();

        assert!(job.generate(small(), 0).is_ok());
        assert_eq!(job.status(), Status::Loading);
    }

    #[test]
    fn a_generation_delivers_a_world_snapshots_palette_and_materials() {
        let mut job = WorldUpdateJob::new();

        job.generate(small(), 0).unwrap();

        assert_eq!(poll_until(&mut job), Finished::Loaded);

        let Some(loaded) = job.take_loaded() else {
            panic!("the finished generation must yield its work");
        };

        assert!(loaded.world.voxel_count() > 0, "the terrain fills");
        assert!(!loaded.snapshots.is_empty(), "the world emits snapshots");
        assert_eq!(
            emit_snapshots(&loaded.world).unwrap(),
            loaded.snapshots,
            "the snapshots are emission of the world they arrive with"
        );

        let occupied: usize = loaded
            .snapshots
            .iter()
            .map(MicroChunkSnapshot::occupied_count)
            .sum();

        assert_eq!(loaded.world.voxel_count(), occupied);
        assert_ne!(
            loaded.palette,
            [Vec4::ZERO; 256],
            "the Vocabulary colours the palette"
        );
        assert_eq!(loaded.materials, Vocabulary::new().materials());
    }

    #[test]
    fn two_generations_from_one_seed_are_equal() {
        let run = |job: &mut WorldUpdateJob| -> SuppliedWorld {
            job.generate(small(), 0).unwrap();

            assert_eq!(poll_until(job), Finished::Loaded);

            job.take_loaded()
                .unwrap_or_else(|| panic!("the run yields its work"))
        };

        let mut first = WorldUpdateJob::new();
        let mut second = WorldUpdateJob::new();

        let a = run(&mut first);
        let b = run(&mut second);

        assert_eq!(
            a.world.iter_voxels().collect::<Vec<_>>(),
            b.world.iter_voxels().collect::<Vec<_>>(),
            "one seed fixes the world voxel for voxel"
        );
        assert_eq!(a.snapshots, b.snapshots, "one seed fixes the snapshots");
    }

    #[test]
    fn a_generations_bounds_follow_its_extent() {
        let mut job = WorldUpdateJob::new();

        job.generate(GenerationParams::new(0x5EED, IVec3::splat(16)), 0)
            .unwrap();

        assert_eq!(poll_until(&mut job), Finished::Loaded);

        let loaded = job
            .take_loaded()
            .unwrap_or_else(|| panic!("the run yields its work"));
        let (min, max) = loaded
            .world
            .voxel_bounds()
            .unwrap_or_else(|| panic!("an extent generates terrain"));

        assert_eq!(min.x, -2048, "the extent starts at the lattice corner");
        assert_eq!(max.x, -2048 + 15, "the extent is 16 cells wide");
        assert_eq!(min.z, -2048, "the extent starts at the lattice corner");
        assert_eq!(max.z, -2048 + 15, "the extent is 16 cells deep");
        assert_eq!(min.y, -64, "bedrock is the floor");
        assert!(
            (-64..=32).contains(&max.y),
            "the surface sits inside the height range, found {}",
            max.y
        );
    }

    #[test]
    fn a_request_while_a_generation_is_in_flight_is_refused() {
        let mut job = WorldUpdateJob::new();

        job.generate(small(), 0).unwrap();

        assert!(matches!(job.generate(small(), 0), Err(Refusal::Busy)));
        assert!(matches!(
            job.load(source(one_voxel_world()), 0),
            Err(Refusal::Busy)
        ));
        assert!(matches!(job.clear(0), Err(Refusal::Busy)));
        assert_eq!(job.status(), Status::Loading, "the refusal changed nothing");
    }

    #[test]
    fn a_load_follows_a_generation_and_a_generation_follows_a_load() {
        let mut job = WorldUpdateJob::new();

        job.generate(small(), 0).unwrap();
        assert_eq!(poll_until(&mut job), Finished::Loaded);

        let generated = job
            .take_loaded()
            .unwrap_or_else(|| panic!("the generation yields"));

        job.arrive();

        job.load(source(one_voxel_world()), 0).unwrap();
        assert_eq!(poll_until(&mut job), Finished::Loaded);

        let loaded = job
            .take_loaded()
            .unwrap_or_else(|| panic!("the load yields"));

        job.arrive();

        job.generate(small(), 0).unwrap();
        assert_eq!(poll_until(&mut job), Finished::Loaded);

        let regenerated = job
            .take_loaded()
            .unwrap_or_else(|| panic!("the generation yields"));

        assert_eq!(
            regenerated.world.iter_voxels().collect::<Vec<_>>(),
            generated.world.iter_voxels().collect::<Vec<_>>(),
            "the generation after the load is the same world"
        );
        assert_ne!(
            loaded.world.iter_voxels().collect::<Vec<_>>(),
            generated.world.iter_voxels().collect::<Vec<_>>(),
            "the load brought different content"
        );
    }

    #[test]
    fn a_generation_past_the_cell_budget_still_succeeds() {
        let mut job = WorldUpdateJob::new();

        let budget = crate::world::budget::set_cell_budget(0);

        job.generate(small(), 0).unwrap();

        assert_eq!(
            poll_until(&mut job),
            Finished::Loaded,
            "a Generation never consults the cell budget"
        );

        drop(budget);
    }

    #[test]
    fn a_failed_generation_reports_a_reason() {
        let mut job = WorldUpdateJob::new();

        job.generate(GenerationParams::new(0x5EED, IVec3::new(0, -1, 0)), 0)
            .unwrap();

        assert_eq!(poll_until(&mut job), Finished::Failed);
        assert_eq!(job.status(), Status::Failed);
        assert!(
            job.error()
                .is_some_and(|error| error.contains("negative component")),
            "the failure names the reason"
        );
        assert!(job.take_loaded().is_none(), "no world came out of it");
    }

    #[test]
    fn a_job_reports_how_far_its_generation_has_got() {
        let mut job = WorldUpdateJob::new();
        job.generate(small(), 0).unwrap();

        assert!(
            job.progress().abs() < f64::EPSILON,
            "a fresh generation has got nowhere"
        );

        assert_eq!(poll_until(&mut job), Finished::Loaded);

        assert!(
            job.progress() < 1.0,
            "the background work is not the world being resident"
        );

        job.arrive();

        assert!((job.progress() - 1.0).abs() < f64::EPSILON);
    }
}
