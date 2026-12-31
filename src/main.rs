//! The gateway: joins browsers to UDP game servers. See the README.

mod gateway;

use gateway::settings::Settings;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
browser-transport: lets people play in the browser on a UDP game server

  browser-transport --config FILE           run with these settings
  browser-transport --config FILE --check   only say whether they are right, and
                                            try to listen for a moment
  browser-transport --dev                   try it on this computer: a page, a small
                                            game and a certificate for the moment
      --port PORT                           for the page, 4480 if not given
      --server ADDRESS                      also offer your own UDP server as `zone`
  browser-transport --version
  browser-transport --help
";

enum Task {
    Help,
    Version,
    Check(PathBuf),
    Run(PathBuf),
    Dev(gateway::dev::Options),
}

fn read_arguments(mut given: impl Iterator<Item = String>) -> Result<Task, String> {
    let (mut config, mut check, mut dev) = (None, false, false);
    let (mut port, mut server) = (None, None);
    while let Some(argument) = given.next() {
        let mut value = |what: &str| {
            given
                .next()
                .ok_or(format!("{argument} needs {what} behind it"))
        };
        match argument.as_str() {
            "--help" | "-h" => return Ok(Task::Help),
            "--version" | "-V" => return Ok(Task::Version),
            "--config" => config = Some(PathBuf::from(value("a file")?)),
            "--check" => check = true,
            "--dev" => dev = true,
            "--port" => {
                let text = value("a number")?;
                port = Some(text.parse().map_err(|_| format!("{text} is not a port"))?);
            }
            "--server" => {
                let text = value("an address")?;
                server = Some(gateway::settings::server_address(&text)?);
            }
            other => return Err(format!("{other} is not known")),
        }
    }
    let for_dev = port.is_some() || server.is_some();
    match (config, check, dev) {
        (Some(_), _, true) => Err("--dev has its own settings, so leave --config out".into()),
        (Some(_), ..) if for_dev => Err("--port and --server belong to --dev".into()),
        (Some(file), true, false) => Ok(Task::Check(file)),
        (Some(file), false, false) => Ok(Task::Run(file)),
        (None, false, true) => Ok(Task::Dev(gateway::dev::Options {
            port: port.unwrap_or(4480),
            server,
        })),
        (None, true, _) => Err("--check needs --config FILE".into()),
        (None, false, false) => Err("give --config FILE or --dev".into()),
    }
}

fn main() -> ExitCode {
    let task = match read_arguments(std::env::args().skip(1)) {
        Ok(task) => task,
        Err(error) => {
            eprintln!("browser-transport: {error}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    let result = match task {
        Task::Help => {
            print!("{HELP}");
            Ok(())
        }
        Task::Version => {
            println!("browser-transport {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Task::Check(file) => Settings::read(&file).and_then(|settings| {
            let certificate = gateway::certificate::load(&settings)?;
            start(async {
                let untried = gateway::try_addresses(&settings, &certificate).await?;
                for one in &untried {
                    println!("not tried: {one}");
                }
                println!("{} is right", file.display());
                Ok(())
            })
        }),
        Task::Run(file) => Settings::read(&file).and_then(|settings| {
            let certificate = gateway::certificate::load(&settings)?;
            start(gateway::run(settings, certificate))
        }),
        Task::Dev(options) => start(gateway::dev::run(options)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("browser-transport: {error}");
            ExitCode::FAILURE
        }
    }
}

fn start(work: impl Future<Output = Result<(), String>>) -> Result<(), String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start: {error}"))?
        .block_on(work)
}
