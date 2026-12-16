mod app;

use app::{App, benchmark, capture, launch};
use winit::event_loop::EventLoop;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().collect();
    let launch = match launch::parse(&args).map_err(anyhow::Error::msg)? {
        launch::Command::Help => {
            print!("{}", launch::HELP);

            return Ok(());
        }
        launch::Command::Launch(launch) => launch,
    };

    if let Some(request) = &launch.capture {
        return capture::run(&launch, request);
    }

    if let Some(request) = &launch.benchmark {
        return benchmark::run(&launch, request);
    }

    let event_loop = EventLoop::new()?;

    let mut app = App::new(&event_loop, launch)?;

    event_loop.run_app(&mut app)?;

    Ok(())
}
