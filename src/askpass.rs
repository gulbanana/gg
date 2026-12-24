//! Credential relay for git/ssh operations.
//!
//! Git and SSH support delegating credential prompts to an external program via
//! `GIT_ASKPASS` / `SSH_ASKPASS`. GG uses this by setting those variables to point
//! at its own binary, then communicating over a local socket so the main process
//! can supply (or record) credentials without a terminal. Prompts include a key
//! to match answers to questions.
//!
//! Flow:
//! 1. Worker operations spin up a named-pipe/unix-socket listener and set env
//!    vars so that git/ssh will invoke the current binary as the askpass program.
//! 2. Git spawns `gg` with the null-terminated prompt as `argv[1]`. [`run_askpass`]
//!    detects `GG_ASKPASS_SOCKET`, enters client mode, and forwards the prompt via IPC.
//! 3. The server replies `OK:<credential>` or `NO`, and the client prints to stdout
//!    (which git reads) or exits non-zero.
use crate::messages::InputResponse;
use anyhow::{Context, Result, anyhow};
use interprocess::local_socket::{
    GenericFilePath, Listener, ListenerNonblockingMode, ListenerOptions, Stream, ToFsName,
    traits::{Listener as _, Stream as _},
};
use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    io::{BufRead, BufReader, ErrorKind, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use uuid::Uuid;

/// Handle to a running askpass server. Stopped automatically on drop.
pub struct AskpassThread {
    pub environment: HashMap<OsString, OsString>,
    stop_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for AskpassThread {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Entry point when `gg` is re-invoked as an askpass helper by git/ssh.
///
/// Returns `Some` if `GG_ASKPASS_SOCKET` is set (i.e. we were spawned as a
/// credential helper), `None` otherwise so the caller can continue with
/// normal startup.
pub fn run_askpass() -> Option<Result<()>> {
    let socket_path = env::var("GG_ASKPASS_SOCKET").ok()?;
    Some(askpass_client(socket_path).context("askpass_client"))
}

/// Start an askpass server that listens for credential requests from child
/// git/ssh processes. `input` supplies known credentials; any unrecognized
/// prompts are recorded into `prompts` so the UI can surface them.
///
/// Failure to bind the socket is non-fatal — most operations don't need
/// credentials, so we just return an empty environment in that case.
pub fn serve_askpass(
    input: Option<InputResponse>,
    prompts: Arc<Mutex<Vec<String>>>,
) -> AskpassThread {
    let stop_flag = Arc::new(AtomicBool::new(false));

    // socket for the askpass process to call back into this process
    let socket_name = format!("gg-askpass-{}", Uuid::new_v4());
    let socket_path = if cfg!(windows) {
        PathBuf::from(format!(r"\\.\pipe\{}", socket_name))
    } else {
        env::temp_dir().join(format!("{}.sock", socket_name))
    };

    // try to set up IPC, but allow failure - most people don't actually need it
    let handle = match socket_path.clone().to_fs_name::<GenericFilePath>() {
        Ok(name) => match ListenerOptions::new().name(name).create_sync() {
            Ok(listener) => {
                let response = input;
                let prompts_clone = Arc::clone(&prompts);
                let stop_flag_clone = Arc::clone(&stop_flag);
                #[cfg(unix)]
                let socket_path_clone = socket_path.clone();

                Some(thread::spawn(move || {
                    if let Err(err) =
                        askpass_server(listener, response, prompts_clone, stop_flag_clone)
                    {
                        log::error!("askpass_server: {:#?}", err);
                    }
                    #[cfg(unix)]
                    let _ = std::fs::remove_file(&socket_path_clone);
                }))
            }
            Err(e) => {
                log::warn!("Failed to start askpass server: {}", e);
                None
            }
        },
        Err(e) => {
            log::warn!("Invalid askpass socket path: {}", e);
            None
        }
    };

    // if we did manage to start a server, specify environment variables which cause git to invoke gg as a client
    let environment = if handle.is_some()
        && let Ok(exe_path) = env::current_exe()
    {
        HashMap::from([
            ("GIT_ASKPASS".into(), exe_path.clone().into()),
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
            ("SSH_ASKPASS".into(), exe_path.into()),
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
            ("GG_ASKPASS_SOCKET".into(), socket_path.into()),
        ])
    } else {
        HashMap::new()
    };

    AskpassThread {
        environment,
        stop_flag,
        handle,
    }
}

/// Client side: connect to the server, send the prompt from argv[1], and
/// print the credential to stdout for git/ssh to read.
fn askpass_client(socket_path: String) -> Result<()> {
    // the prompt is supplied to askpass as our first argument
    let prompt = env::args().nth(1).unwrap_or_default();

    // write to stdout or exit non-zero
    match request_credential(socket_path.into(), &prompt)? {
        Some(credential) => {
            println!("{credential}");
            Ok(())
        }
        None => Err(anyhow!("credential unavailable")),
    }
}

fn request_credential(socket_path: OsString, prompt: &str) -> Result<Option<String>> {
    let name = socket_path
        .to_fs_name::<GenericFilePath>()
        .map_err(|e| anyhow!("invalid socket path: {}", e))?;

    let stream =
        Stream::connect(name).map_err(|e| anyhow!("failed to connect to askpass socket: {}", e))?;

    let mut writer = &stream;
    write!(writer, "{prompt}\0")?; // argv can't contain NUL, so neither can the prompt
    writer.flush()?;

    let mut response = String::new();
    BufReader::new(&stream).read_line(&mut response)?;
    let response = response.strip_suffix('\n').context("truncated response")?; // not trim() - spaces are valid

    // the server responds OK or NO; we return None if the user hasn't answered
    Ok(response.strip_prefix("OK:").map(str::to_owned))
}

/// Server loop: accepts connections until `stop_flag` is set. Uses
/// non-blocking mode so we can poll the flag between accept attempts.
fn askpass_server(
    listener: Listener,
    response: Option<InputResponse>,
    prompts: Arc<Mutex<Vec<String>>>,
    stop_flag: Arc<AtomicBool>,
) -> Result<()> {
    // so that we can check stop_flag
    listener
        .set_nonblocking(ListenerNonblockingMode::Both)
        .context("set_nonblocking")?;

    while !stop_flag.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok(stream) => {
                // one broken client mustn't take credentials away from the others
                if let Err(err) = handle_askpass_request(stream, &response, &prompts) {
                    log::error!("handle_askpass_request: {err:#}");
                }
            }
            Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                // spin until the client starts
                thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                return Err(e.into());
            }
        }
    }

    Ok(())
}

/// Handle a single askpass connection: read the prompt, look it up in the
/// supplied credentials, and reply `OK:<value>` or `NO`.
fn handle_askpass_request(
    mut stream: Stream,
    response: &Option<InputResponse>,
    prompts: &Mutex<Vec<String>>,
) -> Result<()> {
    stream.set_nonblocking(false)?;

    let mut request = Vec::new();
    BufReader::new(&stream).read_until(0, &mut request)?;
    let prompt = request.strip_suffix(b"\0").context("truncated request")?;
    let prompt = str::from_utf8(prompt)?.trim();
    log::debug!("askpass prompt: {prompt:?}");

    let credential = response.as_ref().and_then(|input| input.fields.get(prompt));
    // the value itself must stay out of the logs
    log::debug!("askpass credential released: {}", credential.is_some());

    if let Some(credential) = credential {
        writeln!(stream, "OK:{credential}")?;
    } else {
        prompts.lock().unwrap().push(prompt.to_owned());
        writeln!(stream, "NO")?;
    }
    stream.flush()?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// as sent by OpenSSH 10.6 for an unknown host
    const HOST_KEY_PROMPT: &str = "The authenticity of host 'example.com (192.0.2.1)' can't be established.\n\
        ED25519 key fingerprint is: SHA256:AAAA\n\
        This key is not known by any other names.\n\
        Are you sure you want to continue connecting (yes/no/[fingerprint])? ";

    fn answers(answers: &[(&str, &str)]) -> Option<InputResponse> {
        let fields = answers
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        Some(InputResponse { fields })
    }

    /// returns the prompts which weren't answered
    fn with_server(input: Option<InputResponse>, f: impl FnOnce(&AskpassThread)) -> Vec<String> {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let server = serve_askpass(input, Arc::clone(&prompts));
        f(&server);
        drop(server);
        prompts.lock().unwrap().clone()
    }

    fn socket_path(server: &AskpassThread) -> OsString {
        server
            .environment
            .get(&OsString::from("GG_ASKPASS_SOCKET"))
            .expect("socket env set")
            .clone()
    }

    fn ask(server: &AskpassThread, prompt: &str) -> Option<String> {
        request_credential(socket_path(server), prompt).expect("request")
    }

    #[test]
    fn test_ipc_with_credentials() {
        let requested = with_server(answers(&[("Password", " secret 123 ")]), |server| {
            assert_eq!(ask(server, "Password").as_deref(), Some(" secret 123 "));
        });

        assert!(requested.is_empty());
    }

    #[test]
    fn test_ipc_without_credentials() {
        let requested = with_server(None, |server| {
            assert_eq!(ask(server, "Username for 'https://github.com': "), None);
        });

        assert_eq!(requested, ["Username for 'https://github.com':"]);
    }

    #[test]
    fn test_multiline_prompt_is_requested_in_full() {
        let requested = with_server(None, |server| {
            assert_eq!(ask(server, HOST_KEY_PROMPT), None);
        });

        assert_eq!(requested, [HOST_KEY_PROMPT.trim()]);
    }

    #[test]
    fn test_host_key_answer_is_bound_to_fingerprint() {
        with_server(answers(&[(HOST_KEY_PROMPT.trim(), "yes")]), |server| {
            assert_eq!(ask(server, HOST_KEY_PROMPT).as_deref(), Some("yes"));

            // someone else answers the retried connection
            let swapped = HOST_KEY_PROMPT.replace("SHA256:AAAA", "SHA256:BBBB");
            assert_eq!(ask(server, &swapped), None);
        });
    }

    #[test]
    fn test_survives_bad_requests() {
        with_server(answers(&[("Password", "secret123")]), |server| {
            for request in ["", "unterminated"] {
                let name = socket_path(server)
                    .to_fs_name::<GenericFilePath>()
                    .expect("valid path");
                let mut stream = Stream::connect(name).expect("connect");
                stream.write_all(request.as_bytes()).expect("write");
            }
            assert_eq!(ask(server, &"x".repeat(100_000)), None);

            assert_eq!(ask(server, "Password").as_deref(), Some("secret123"));
        });
    }
}
