use crate::{engine::{self, Engine}, settings::{Codec, Settings, Source}};
use anyhow::{Context, Result, bail, ensure};
use interprocess::local_socket::{GenericFilePath, ListenerNonblockingMode, ListenerOptions, Name, Stream, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, io::{self, BufRead, BufReader, Read, Write}, path::PathBuf, sync::{Arc, atomic::{AtomicUsize, Ordering}}, thread, time::Duration};

const VERSION: u32 = 1;
const MESSAGE_LIMIT: u64 = 128 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "command", content = "args", rename_all = "snake_case")]
pub enum Command {
    Start,
    Stop,
    Save,
    Status,
    Quit,
    Settings,
    UpdateSettings(Settings),
    Sources(Source),
    AudioTargets,
    SetAudioTarget(Option<String>),
    Encoders(Codec),
    ConfigureShortcut,
    SetShortcut(String),
    RetryShortcut,
}

#[derive(Serialize, Deserialize)]
struct Request { version: u32, request: Command }

#[derive(Serialize, Deserialize)]
struct Response { result: Option<Value>, error: Option<String> }

fn runtime_dir() -> Result<PathBuf> {
    let dirs = crate::settings::project_dirs()?;
    #[cfg(unix)]
    {
        use std::{fs::DirBuilder, os::unix::{fs::{DirBuilderExt, MetadataExt}}};
        // Use the per-user runtime directory when provided by the desktop session.
        let uid = unsafe { libc::geteuid() };
        let path = dirs.runtime_dir().map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join(format!("socs-{uid}")));
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o077 == 0,
            "The SOCS runtime directory must be private to the current user");
        Ok(path)
    }
    #[cfg(windows)]
    {
        let path = dirs.cache_dir().join("runtime");
        fs::create_dir_all(&path)?;
        Ok(path)
    }
}

#[cfg(unix)]
fn name() -> Result<Name<'static>> { Ok(runtime_dir()?.join("engine.sock").to_fs_name::<GenericFilePath>()?) }

#[cfg(windows)]
fn name() -> Result<Name<'static>> {
    use interprocess::local_socket::GenericNamespaced;
    format!("socs-{}", crate::platform::session_identity()?).to_ns_name::<GenericNamespaced>().map_err(Into::into)
}

fn read_message<T: serde::de::DeserializeOwned>(stream: &Stream) -> Result<T> {
    let mut buffer = Vec::new();
    let mut reader = BufReader::new(stream.take(MESSAGE_LIMIT));
    reader.read_until(b'\n', &mut buffer)?;
    ensure!(buffer.last() == Some(&b'\n'), "Missing or oversized IPC message");
    Ok(serde_json::from_slice(&buffer)?)
}

fn send_message(mut stream: &Stream, data: &impl Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec(data)?;
    bytes.push(b'\n');
    ensure!(bytes.len() as u64 <= MESSAGE_LIMIT, "IPC message exceeds the size limit");
    stream.write_all(&bytes)?;
    Ok(())
}

pub fn request(command: Command) -> Result<Value> {
    let stream = Stream::connect(name()?).context("SOCS recording engine is not running")?;
    send_message(&stream, &Request { version: VERSION, request: command })?;
    let response: Response = read_message(&stream)?;
    if let Some(error) = response.error { bail!(error); }
    Ok(response.result.unwrap_or(Value::Null))
}

pub fn launch() -> Result<()> {
    if request(Command::Status).is_ok() { return Ok(()); }
    let current = std::env::current_exe()?;
    let executable = if current.file_stem().and_then(|name| name.to_str()) == Some("socs") {
        current
    } else {
        current.with_file_name(if cfg!(windows) { "socs.exe" } else { "socs" })
    };
    let mut launch = std::process::Command::new(&executable);
    launch.arg("--engine").stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        launch.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // The recorder must stay alive if its launching desktop or terminal exits.
        unsafe { launch.pre_exec(|| if libc::setsid() < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }); }
    }
    let mut child = launch.spawn().with_context(|| format!("Cannot launch {}", executable.display()))?;
    let connected = (0..100).any(|_| {
        thread::sleep(Duration::from_millis(30));
        request(Command::Status).is_ok()
    });
    thread::spawn(move || { let _ = child.wait(); });
    ensure!(connected, "The SOCS recording engine failed to start");
    Ok(())
}

pub fn serve() -> Result<()> {
    let directory = runtime_dir()?;
    let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(directory.join("engine.lock"))?;
    lock.try_lock().context("Another SOCS engine is already running")?;
    #[cfg(unix)]
    match fs::remove_file(directory.join("engine.sock")) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let options = ListenerOptions::new().name(name()?).nonblocking(ListenerNonblockingMode::Accept);
    #[cfg(windows)]
    let options = crate::platform::private_listener(options)?;
    let listener = options.create_sync()?;
    let engine = Engine::new()?;
    engine.enable_shortcut();
    let clients = Arc::new(AtomicUsize::new(0));
    while !engine.finished() {
        let stream = match listener.accept() {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(30));
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if clients.load(Ordering::Relaxed) >= 16 { continue; }
        clients.fetch_add(1, Ordering::Relaxed);
        let engine = engine.clone();
        let clients = clients.clone();
        thread::spawn(move || {
            let _ = stream.set_recv_timeout(Some(Duration::from_secs(3)));
            let _ = stream.set_send_timeout(Some(Duration::from_secs(3)));
            let response = read_message::<Request>(&stream).and_then(|request| {
                ensure!(request.version == VERSION, "Incompatible SOCS IPC protocol");
                handle(&engine, request.request)
            });
            let response = match response {
                Ok(result) => Response { result: Some(result), error: None },
                Err(error) => Response { result: None, error: Some(format!("{error:#}")) },
            };
            let _ = send_message(&stream, &response);
            clients.fetch_sub(1, Ordering::Relaxed);
        });
    }
    while clients.load(Ordering::Relaxed) > 0 { thread::sleep(Duration::from_millis(10)); }
    Ok(())
}

fn handle(engine: &Engine, command: Command) -> Result<Value> {
    Ok(match command {
        Command::Start => json!(engine.start()?),
        Command::Stop => { engine.stop(); Value::Null }
        Command::Quit => { engine.quit(); Value::Null }
        Command::Save => json!(engine.save()?),
        Command::Status => json!(engine.status()),
        Command::Settings => json!(engine.settings()),
        Command::UpdateSettings(settings) => json!(engine.update_settings(settings)?),
        Command::Sources(source) => json!(engine::sources(source)?),
        Command::AudioTargets => json!(engine::audio_targets()?),
        Command::SetAudioTarget(target) => json!(engine.set_audio_target(target)?),
        Command::Encoders(codec) => json!(engine::encoders(codec)),
        Command::ConfigureShortcut => {
            #[cfg(target_os = "linux")]
            engine.configure_shortcut()?;
            #[cfg(not(target_os = "linux"))]
            bail!("Desktop shortcut settings are unavailable on this platform");
            #[cfg(target_os = "linux")]
            Value::Null
        }
        Command::SetShortcut(shortcut) => json!(engine.set_shortcut(&shortcut)?),
        Command::RetryShortcut => {
            #[cfg(target_os = "linux")]
            engine.enable_shortcut();
            Value::Null
        }
    })
}
