use std::{
    env,
    ffi::{OsString, c_void},
    fs::OpenOptions,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::AsRawHandle,
    },
    path::PathBuf,
    ptr::{null, null_mut},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    runtime::Builder,
    task::JoinSet,
    time::{Instant, sleep, timeout},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, HANDLE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        },
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, SECURITY_ATTRIBUTES,
        TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenElevation,
        TokenIntegrityLevel, TokenUser,
    },
    Storage::FileSystem::{SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT},
    System::{
        Pipes::GetNamedPipeServerProcessId,
        Threading::{
            CREATE_NEW_PROCESS_GROUP, CreateProcessW, DETACHED_PROCESS, GetCurrentProcess,
            OpenProcess, OpenProcessToken, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW, STARTUPINFOW,
        },
    },
};

use crate::{
    jobs::Manager,
    protocol::{Action, MAX_FRAME, Reply, Request, VERSION},
    store::{Root, digest, file_digest},
};

const CONNECT_LIMIT: Duration = Duration::from_secs(5);
const REPLY_LIMIT: Duration = Duration::from_secs(75);
const FRAME_LIMIT: Duration = Duration::from_secs(5);
const MAX_CLIENTS: usize = 12;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: This value owns a Win32 handle returned by OpenProcess or OpenProcessToken.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct LocalBuffer(*mut c_void);

impl Drop for LocalBuffer {
    fn drop(&mut self) {
        // SAFETY: The pointer was allocated by an API that requires LocalFree.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn token(process: HANDLE) -> Result<Handle> {
    let mut handle = null_mut();
    // SAFETY: The handle output is valid and the process handle is live.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut handle) } == 0 {
        return Err(io::Error::last_os_error()).context("Open Windows token");
    }
    Ok(Handle(handle))
}

fn user_sid(process: HANDLE) -> Result<String> {
    let token = token(process)?;
    let mut len = 0;
    // SAFETY: The first call gets the required size, and the second supplies aligned storage.
    unsafe {
        GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len);
    }
    ensure!(
        (std::mem::size_of::<TOKEN_USER>() as u32..=4096).contains(&len),
        "Invalid Windows SID buffer size"
    );
    let mut buffer = vec![0usize; (len as usize).div_ceil(std::mem::size_of::<usize>())];
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            len,
            &mut len,
        )
    };
    ensure!(ok != 0, "Failed to query the Windows user SID");
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let mut text = null_mut();
    ensure!(
        unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) } != 0,
        "Failed to format user SID"
    );
    let _allocated = LocalBuffer(text.cast());
    // SAFETY: ConvertSidToStringSidW returned a live, NUL-terminated UTF-16 string.
    let len = unsafe { (0..).find(|index| *text.add(*index) == 0).unwrap() };
    Ok(String::from_utf16(unsafe {
        std::slice::from_raw_parts(text, len)
    })?)
}

pub(crate) fn current_token_is_elevated() -> Result<bool> {
    let token = token(unsafe { GetCurrentProcess() })?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: The output and its size match TokenElevation.
    ensure!(
        unsafe {
            GetTokenInformation(
                token.0,
                TokenElevation,
                (&mut elevation as *mut TOKEN_ELEVATION).cast(),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut size,
            )
        } != 0,
        "Failed to query token elevation"
    );
    Ok(elevation.TokenIsElevated != 0)
}

fn current_integrity() -> Result<u32> {
    let token = token(unsafe { GetCurrentProcess() })?;
    let mut len = 0;
    // SAFETY: The first call obtains the size, and the second supplies aligned storage.
    unsafe {
        GetTokenInformation(token.0, TokenIntegrityLevel, null_mut(), 0, &mut len);
    }
    ensure!(
        (std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32..=4096).contains(&len),
        "Invalid token integrity size"
    );
    let mut buffer = vec![0usize; (len as usize).div_ceil(std::mem::size_of::<usize>())];
    ensure!(
        unsafe {
            GetTokenInformation(
                token.0,
                TokenIntegrityLevel,
                buffer.as_mut_ptr().cast(),
                len,
                &mut len,
            )
        } != 0,
        "Unable to query token integrity"
    );
    let label = unsafe { &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() };
    let count = unsafe { *GetSidSubAuthorityCount(label.Label.Sid) };
    ensure!(count > 0, "Invalid integrity SID");
    Ok(unsafe { *GetSidSubAuthority(label.Label.Sid, u32::from(count - 1)) })
}

fn endpoint(root: &Root, sid: &str, integrity: u32) -> String {
    let key = format!(
        "{sid}|{integrity}|{}",
        root.path().to_string_lossy().to_lowercase()
    );
    format!(
        r"\\.\pipe\cirnet-toolchains-v{VERSION}-{}",
        digest(key.as_bytes())
    )
}

fn listener(name: &str, sid: &str, integrity: u32, first: bool) -> Result<NamedPipeServer> {
    // Protect the DACL from inheritance and allow only the service's Windows user.
    let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})S:(ML;;NW;;;S-1-16-{integrity})")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor = null_mut();
    // SAFETY: The SDDL is terminated and the output pointer is initialized by Windows.
    ensure!(
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            )
        } != 0,
        "Failed to create named pipe ACL"
    );
    let descriptor = LocalBuffer(descriptor);
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: CreateNamedPipe receives valid noninheritable attributes with a live security descriptor.
    Ok(unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .max_instances(MAX_CLIENTS + 1)
            .create_with_security_attributes_raw(
                name,
                (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
            )?
    })
}

fn peer_executable(client: &NamedPipeClient, sid: &str) -> Result<PathBuf> {
    let mut pid = 0;
    // SAFETY: The pipe handle is live and pid points to a u32 output.
    ensure!(
        unsafe { GetNamedPipeServerProcessId(client.as_raw_handle().cast(), &mut pid) } != 0,
        "Cannot identify the Toolchains pipe server"
    );
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    ensure!(
        !process.0.is_null() && user_sid(process.0)? == sid,
        "Toolchains pipe belongs to another Windows user"
    );
    let mut name = vec![0u16; 32768];
    let mut len = name.len() as u32;
    // SAFETY: The process handle and writable UTF-16 buffer remain valid for the call.
    ensure!(
        unsafe { QueryFullProcessImageNameW(process.0, 0, name.as_mut_ptr(), &mut len) } != 0,
        "Cannot identify the Toolchains service executable"
    );
    Ok(PathBuf::from(OsString::from_wide(&name[..len as usize])))
}

pub fn serve(root: Root) -> Result<()> {
    ensure!(
        !current_token_is_elevated()?,
        "Run Toolchains with a standard user token"
    );
    let singleton = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.path().join("service.lock"))?;
    singleton
        .try_lock()
        .context("Toolchains service already owns this root")?;
    let sid = user_sid(unsafe { GetCurrentProcess() })?;
    let integrity = current_integrity()?;
    let name = endpoint(&root, &sid, integrity);
    let idle = env::var("CIRNET_TOOLCHAINS_IDLE_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (2..=3600).contains(value))
        .unwrap_or(120);
    let rt = Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let mut accepting = listener(&name, &sid, integrity, true)?;
        let manager = Manager::open(root)?;
        let mut clients = JoinSet::new();
        let mut last_active = Instant::now();
        loop {
            if manager.stopping() {
                break;
            }
            if !clients.is_empty() || !manager.idle() {
                last_active = Instant::now();
            }
            if last_active.elapsed() >= Duration::from_secs(idle) {
                break;
            }
            tokio::select! {
                connection = accepting.connect(), if clients.len() < MAX_CLIENTS => {
                    connection?;
                    let next = listener(&name, &sid, integrity, false)?;
                    let connected = std::mem::replace(&mut accepting, next);
                    clients.spawn(reply_to(connected, Arc::clone(&manager)));
                    last_active = Instant::now();
                }
                _ = clients.join_next(), if !clients.is_empty() => {}
                _ = sleep(Duration::from_millis(250)) => {}
            }
        }
        drop(accepting);
        while clients.join_next().await.is_some() {}
        Ok(())
    })
}

fn spawn_service(root: &Root) -> Result<()> {
    let executable = env::current_exe()?;
    let application: Vec<_> = executable.as_os_str().encode_wide().chain([0]).collect();
    let directory: Vec<_> = root.path().as_os_str().encode_wide().chain([0]).collect();
    let mut command: Vec<_> = ['"' as u16]
        .into_iter()
        .chain(executable.as_os_str().encode_wide())
        .chain("\" serve".encode_utf16())
        .chain([0])
        .collect();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..STARTUPINFOW::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: The Win32 inputs are valid for the call, and successful outputs own both handles.
    // The service inherits the user environment but no handles from its launcher or terminal.
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
            null(),
            directory.as_ptr(),
            &startup,
            &mut process,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error()).context("Launch Toolchains service");
    }
    let _process = Handle(process.hProcess);
    let _thread = Handle(process.hThread);
    Ok(())
}

pub fn call(root: &Root, request: &Request, start: bool) -> Result<Reply> {
    let sid = user_sid(unsafe { GetCurrentProcess() })?;
    let endpoint = endpoint(root, &sid, current_integrity()?);
    let rt = Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let mut options = ClientOptions::new();
        options.security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION);
        let digest = file_digest(&env::current_exe()?)?;
        let deadline = Instant::now() + CONNECT_LIMIT;
        let mut launched = false;
        let mut replacing = false;
        loop {
            match options.open(&endpoint) {
                Ok(mut pipe) => {
                    let executable = peer_executable(&pipe, &sid)?;
                    let peer_digest = file_digest(&executable)?;
                    if peer_digest == digest {
                        return exchange(&mut pipe, request).await;
                    }
                    if matches!(request.action, Action::Status {}) && !start {
                        let mut reply = exchange(&mut pipe, request).await?;
                        if let Some(status) = &mut reply.result {
                            status["client_matches_service"] = false.into();
                            status["peer_executable"] = serde_json::to_value(executable)?;
                            status["peer_sha256"] = peer_digest.into();
                        }
                        return Ok(reply);
                    }
                    if matches!(request.action, Action::Stop {}) {
                        return exchange(&mut pipe, request).await;
                    }
                    if !start {
                        return Ok(Reply::failure("stale_service", "The running Toolchains service differs from the selected client. Start the selected client to replace it when idle."));
                    }
                    if !replacing {
                        // Stop checks the queue and closes admission under the same lock.
                        let stopped = exchange(&mut pipe, &Request::new(Action::Stop {})).await?;
                        if !stopped.ok {
                            let detail = stopped.error.map(|error| error.message).unwrap_or_default();
                            return Ok(Reply::failure("stale_service", format!("The selected Toolchains client differs from the running service. Replacement was deferred. {detail}")));
                        }
                        replacing = true;
                    }
                }
                Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) && start => {
                    if !launched && service_lock_is_free(root)? {
                        spawn_service(root)?;
                        launched = true;
                    }
                }
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {}
                Err(error) => return Err(error).context("Connect to Toolchains service"),
            }
            ensure!(Instant::now() < deadline, "Timed out waiting for the selected Toolchains service");
            sleep(Duration::from_millis(40)).await;
        }
    })
}

fn service_lock_is_free(root: &Root) -> Result<bool> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.path().join("service.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

async fn exchange(pipe: &mut NamedPipeClient, request: &Request) -> Result<Reply> {
    timeout(FRAME_LIMIT, send(pipe, request))
        .await
        .context("Request write timed out")??;
    let bytes = timeout(REPLY_LIMIT, receive(pipe))
        .await
        .context("Service reply timed out")??;
    let reply: Reply = serde_json::from_slice(&bytes)?;
    ensure!(
        reply.version == VERSION,
        "Unsupported Toolchains response version"
    );
    Ok(reply)
}

async fn reply_to(mut pipe: NamedPipeServer, manager: Arc<Manager>) {
    let request = timeout(FRAME_LIMIT, receive(&mut pipe)).await;
    let reply = match request {
        Ok(Ok(bytes)) => match serde_json::from_slice::<Request>(&bytes) {
            Ok(request) if request.version == VERSION => {
                match tokio::task::spawn_blocking(move || manager.dispatch(request.action)).await {
                    Ok(Ok(result)) => Reply::success(result),
                    Ok(Err(error)) => Reply::failure("operation_failed", format!("{error:#}")),
                    Err(_) => {
                        Reply::failure("internal_error", "Service operation failed unexpectedly")
                    }
                }
            }
            Ok(_) => Reply::failure(
                "unsupported_version",
                format!("Use protocol version {VERSION}"),
            ),
            Err(_) => Reply::failure(
                "invalid_request",
                "Request is not a valid Toolchains command",
            ),
        },
        _ => Reply::failure(
            "invalid_frame",
            "Request is missing, oversized or timed out",
        ),
    };
    // Keep the pipe alive until the client has consumed the reply or disconnected.
    if matches!(
        timeout(FRAME_LIMIT, send_reply(&mut pipe, &reply)).await,
        Ok(Ok(()))
    ) {
        let _ = timeout(FRAME_LIMIT, pipe.read_u8()).await;
    }
}

async fn send_reply(pipe: &mut (impl AsyncWrite + Unpin), reply: &Reply) -> Result<()> {
    let data = serde_json::to_vec(reply)?;
    if data.len() > MAX_FRAME {
        return send(
            pipe,
            &Reply::failure(
                "response_too_large",
                "Use a paged workspace request or query an individual job.",
            ),
        )
        .await;
    }
    write_frame(pipe, &data).await
}

async fn send(pipe: &mut (impl AsyncWrite + Unpin), value: &impl serde::Serialize) -> Result<()> {
    let data = serde_json::to_vec(value)?;
    write_frame(pipe, &data).await
}

async fn write_frame(pipe: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> Result<()> {
    ensure!(
        !data.is_empty() && data.len() <= MAX_FRAME,
        "Toolchains frame exceeds size limit"
    );
    pipe.write_u32_le(data.len() as u32).await?;
    pipe.write_all(data).await?;
    Ok(())
}

async fn receive(pipe: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let len = pipe.read_u32_le().await? as usize;
    ensure!(
        (1..=MAX_FRAME).contains(&len),
        "Invalid Toolchains frame length"
    );
    let mut bytes = vec![0; len];
    pipe.read_exact(&mut bytes).await?;
    Ok(bytes)
}
