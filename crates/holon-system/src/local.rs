use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use tokio::{
    fs,
    io::{AsyncWrite, AsyncWriteExt},
    process::{Child, Command},
    sync::{mpsc, Notify},
};

use super::{
    file::FileHost,
    process::{ProcessHost, ProcessNotStarted, ProcessOutput, RunningProcess},
    DirEntry, EditOptions, EffectiveExecution, FileContent, FileRead, FileStat, ProcessEnvPolicy,
    ProcessRequest, ProcessResult, ProgramInvocation, RemoveOptions, RunningProcessExitStatus,
    StdioSpec, StopSignal, WorkspaceView, WriteOptions,
};

#[derive(Debug, Default)]
pub struct LocalSystem;

/// Process group ID for tracking spawned process groups on Unix
#[derive(Debug, Clone)]
pub struct ProcessGroupId {
    pub pid: u32,
}

#[cfg(unix)]
struct LocalRegisteredProcessGroupProbe {
    frozen_pgid: u32,
}
#[cfg(unix)]
impl super::process::RegisteredProcessGroupProbe for LocalRegisteredProcessGroupProbe {
    fn observe(&self) -> super::process::RegisteredProcessGroupQuiescence {
        use super::process::RegisteredProcessGroupQuiescence as Q;
        let Ok(pgid) = i32::try_from(self.frozen_pgid) else {
            return Q::Unknown;
        };
        if pgid <= 0 {
            return Q::Unknown;
        }
        // Signal zero only probes the original frozen group; it sends no signal.
        let found = unsafe { libc::kill(-pgid, 0) };
        if found == 0 {
            return Q::NonEmpty;
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Q::Empty,
            // EPERM, reuse/unknown membership and all other errors grant nothing.
            _ => Q::Unknown,
        }
    }
}

impl LocalSystem {
    pub fn new() -> Self {
        Self
    }

    #[cfg(unix)]
    fn spawn_in_new_process_group(command: &mut Command) -> Result<()> {
        unsafe {
            command.pre_exec(|| {
                // Create new process group with process group ID = process ID
                libc::setpgid(0, 0);
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }

    /// Send one signal to an entire process group by process group ID.
    #[cfg(unix)]
    fn send_process_group_signal(pgid: u32, signal: libc::c_int, signal_name: &str) -> Result<()> {
        let pgid_neg = -(pgid as i32);
        unsafe {
            if libc::kill(pgid_neg, signal) != 0 {
                let err = std::io::Error::last_os_error();
                // ESRCH = no such process - already exited, treat as success
                let already_dead = err.raw_os_error() == Some(libc::ESRCH)
                    || (signal == libc::SIGKILL && err.raw_os_error() == Some(libc::EPERM));
                if !already_dead {
                    return Err(anyhow!(
                        "failed to send {signal_name} to process group {pgid}: {err}"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Stop a Unix process group without blocking an async worker during the grace period.
    #[cfg(unix)]
    async fn stop_process_group(pgid: u32, signal: StopSignal) -> Result<()> {
        match signal {
            StopSignal::Graceful => {
                Self::send_process_group_signal(pgid, libc::SIGTERM, "SIGTERM")?;
                tokio::time::sleep(Duration::from_millis(100)).await;
                Self::send_process_group_signal(pgid, libc::SIGKILL, "SIGKILL")
            }
            StopSignal::Force => Self::send_process_group_signal(pgid, libc::SIGKILL, "SIGKILL"),
        }
    }

    pub async fn open_output_file(&self, path: &Path) -> Result<tokio::fs::File> {
        let display = path.display().to_string();
        let open_path = path.to_path_buf();
        let file = tokio::task::spawn_blocking(move || {
            holon_domain::private_fs::open_private_file(
                &open_path,
                holon_domain::private_fs::PrivateOpenMode::Truncate,
            )
        })
        .await
        .with_context(|| format!("failed to open {display}"))?
        .with_context(|| format!("failed to open {display}"))?;
        Ok(tokio::fs::File::from_std(file))
    }

    pub fn filesystem_space(&self, path: &Path) -> Result<(u64, u64)> {
        let available = fs2::available_space(path)
            .with_context(|| format!("failed to inspect free space for {}", path.display()))?;
        let total = fs2::total_space(path)
            .with_context(|| format!("failed to inspect total space for {}", path.display()))?;
        Ok((available, total))
    }

    fn build_command(
        &self,
        execution: &EffectiveExecution,
        req: &ProcessRequest,
    ) -> Result<Command> {
        let view = &execution.workspace;
        let cwd = self.command_cwd(view, req)?;
        let mut command = match &req.program {
            ProgramInvocation::Argv { program, args } => {
                let mut command = Command::new(program);
                command.args(args);
                command
            }
            ProgramInvocation::Shell {
                command,
                shell,
                login,
            } => {
                let shell = shell
                    .as_deref()
                    .map(ToString::to_string)
                    .unwrap_or_else(default_shell_program);
                let mut child = Command::new(shell);
                child.arg(if *login { "-lc" } else { "-c" }).arg(command);
                child
            }
        };

        command.current_dir(&cwd).kill_on_drop(true);
        #[cfg(unix)]
        Self::spawn_in_new_process_group(&mut command)?;
        #[cfg(windows)]
        let _ = command;
        match &req.env_policy {
            ProcessEnvPolicy::Inherit => {}
            ProcessEnvPolicy::Exclusive => {
                command.env_clear();
            }
            ProcessEnvPolicy::InheritStripped { remove } => {
                for key in remove {
                    command.env_remove(key);
                }
            }
        }
        for (key, value) in &req.env {
            command.env(key, value);
        }
        command.stdin(stdio(req.stdin));
        command.stdout(if req.capture.stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        command.stderr(if req.capture.stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        Ok(command)
    }

    fn build_pty_command(
        &self,
        execution: &EffectiveExecution,
        req: &ProcessRequest,
    ) -> Result<CommandBuilder> {
        let view = &execution.workspace;
        let cwd = self.command_cwd(view, req)?;
        let mut command = match &req.program {
            ProgramInvocation::Argv { program, args } => {
                let mut argv = Vec::with_capacity(args.len() + 1);
                argv.push(program.clone().into());
                argv.extend(args.iter().cloned().map(Into::into));
                CommandBuilder::from_argv(argv)
            }
            ProgramInvocation::Shell {
                command,
                shell,
                login,
            } => {
                let shell = shell
                    .as_deref()
                    .map(ToString::to_string)
                    .unwrap_or_else(default_shell_program);
                let mut builder = CommandBuilder::new(shell);
                builder.arg(if *login { "-lc" } else { "-c" });
                builder.arg(command);
                builder
            }
        };
        command.cwd(cwd.as_os_str());
        match &req.env_policy {
            ProcessEnvPolicy::Inherit => {}
            ProcessEnvPolicy::Exclusive => command.env_clear(),
            ProcessEnvPolicy::InheritStripped { remove } => {
                for key in remove {
                    command.env_remove(key);
                }
            }
        }
        for (key, value) in &req.env {
            command.env(key, value);
        }
        #[cfg(unix)]
        command.env("HOLON_PROCESS_GROUP", "1");
        Ok(command)
    }

    fn command_cwd(&self, view: &WorkspaceView, req: &ProcessRequest) -> Result<PathBuf> {
        let cwd = req.cwd.clone().unwrap_or_else(|| view.cwd().to_path_buf());
        self.resolve_existing_path(view, &cwd)
    }

    fn spawn_pty_process(
        &self,
        execution: &EffectiveExecution,
        req: ProcessRequest,
    ) -> Result<Box<dyn RunningProcess>> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize::default())
            .context("failed to allocate pty")
            .context(ProcessNotStarted)?;
        let command = self
            .build_pty_command(execution, &req)
            .context(ProcessNotStarted)?;
        let child = pair.slave.spawn_command(command);
        // The Unix PTY backend returns errors before the command starts.
        #[cfg(unix)]
        let child = child.context(ProcessNotStarted);
        let child = child?;
        let process_group_id = child.process_id().map(|pid| ProcessGroupId { pid });
        let killer = child.clone_killer();
        let child = Arc::new(Mutex::new(child));
        let exit_state = Arc::new(Mutex::new(None));
        let exit_notify = Arc::new(Notify::new());
        let wait_child = Arc::clone(&child);
        let wait_exit_state = Arc::clone(&exit_state);
        let wait_exit_notify = Arc::clone(&exit_notify);
        tokio::task::spawn_blocking(move || {
            let result = match wait_child.lock() {
                Ok(mut child) => child
                    .wait()
                    .context("failed to wait for pty process")
                    .map(Into::into)
                    .map_err(|err| format!("{err:#}")),
                Err(_) => Err("failed to lock pty child".to_string()),
            };
            if let Ok(mut guard) = wait_exit_state.lock() {
                *guard = Some(result);
            }
            wait_exit_notify.notify_waiters();
        });
        let stdout = if req.capture.stdout || req.capture.stderr {
            Some(pipe_process_output(
                pair.master
                    .try_clone_reader()
                    .context("failed to clone pty reader")?,
            ))
        } else {
            None
        };
        let writer = Some(
            pair.master
                .take_writer()
                .context("failed to acquire pty writer")?,
        );
        Ok(Box::new(LocalPtyRunningProcess {
            child,
            process_group_id,
            killer: Arc::new(Mutex::new(killer)),
            stdout,
            writer: Arc::new(Mutex::new(writer)),
            exit_state,
            exit_notify,
        }))
    }

    fn resolve_existing_path(&self, view: &WorkspaceView, path: &Path) -> Result<PathBuf> {
        if path.is_absolute() {
            Ok(path.to_path_buf())
        } else {
            let relative = path.to_string_lossy();
            view.resolve_path(relative.as_ref())
        }
    }
}

#[async_trait]
impl ProcessHost for LocalSystem {
    async fn run(
        &self,
        execution: &EffectiveExecution,
        req: ProcessRequest,
    ) -> Result<ProcessResult> {
        let mut command = self.build_command(execution, &req)?;
        let started = Instant::now();
        let mut child = command.spawn().context("failed to spawn process")?;
        #[cfg(unix)]
        let pgid = child.id();

        struct ManagedRunChild {
            child: Option<tokio::process::Child>,
            #[cfg(unix)]
            pgid: Option<u32>,
            armed: bool,
        }

        impl Drop for ManagedRunChild {
            fn drop(&mut self) {
                if self.armed {
                    #[cfg(unix)]
                    if let Some(pgid) = self.pgid {
                        let _ =
                            LocalSystem::send_process_group_signal(pgid, libc::SIGKILL, "SIGKILL");
                    }
                    if let Some(mut child) = self.child.take() {
                        #[cfg(not(unix))]
                        let _ = child.start_kill();
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            handle.spawn(async move {
                                let _ = child.wait().await;
                            });
                        }
                    }
                }
            }
        }

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let mut managed = ManagedRunChild {
            child: Some(child),
            #[cfg(unix)]
            pgid,
            armed: true,
        };

        let read_stdout = async move {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stdout_pipe {
                tokio::io::AsyncReadExt::read_to_end(&mut pipe, &mut buf).await?;
            }
            Ok::<Vec<u8>, std::io::Error>(buf)
        };
        let read_stderr = async move {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                tokio::io::AsyncReadExt::read_to_end(&mut pipe, &mut buf).await?;
            }
            Ok::<Vec<u8>, std::io::Error>(buf)
        };

        let outcome = match req.timeout {
            Some(timeout) => {
                let wait_fut = async {
                    let child_ref = managed.child.as_mut().expect("managed child present");
                    tokio::try_join!(child_ref.wait(), read_stdout, read_stderr)
                };
                match tokio::time::timeout(timeout, wait_fut).await {
                    Ok(joined) => {
                        managed.armed = false;
                        joined?
                    }
                    Err(_) => {
                        managed.armed = false;
                        #[cfg(unix)]
                        if let Some(pgid) = pgid {
                            let _ = Self::send_process_group_signal(pgid, libc::SIGKILL, "SIGKILL");
                        }
                        if let Some(mut child) = managed.child.take() {
                            #[cfg(not(unix))]
                            let _ = child.start_kill();
                            let _ = child.wait().await;
                        }
                        return Err(anyhow!("process timed out"));
                    }
                }
            }
            None => {
                let child_ref = managed.child.as_mut().expect("managed child present");
                let joined = tokio::try_join!(child_ref.wait(), read_stdout, read_stderr)?;
                managed.armed = false;
                joined
            }
        };

        Ok(ProcessResult {
            exit_status: outcome.0,
            stdout: outcome.1,
            stderr: outcome.2,
            duration: started.elapsed(),
        })
    }

    async fn spawn(
        &self,
        execution: &EffectiveExecution,
        req: ProcessRequest,
    ) -> Result<Box<dyn RunningProcess>> {
        if let ProgramInvocation::Shell {
            shell: Some(shell), ..
        } = &req.program
        {
            let shell = Path::new(shell);
            // Tokio may return an error while attaching I/O after spawning.
            // Detect an absent explicit shell while launch is still impossible.
            if shell.is_absolute() {
                if let Err(error) = std::fs::metadata(shell) {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        return Err(anyhow!(error).context(ProcessNotStarted));
                    }
                }
            }
        }
        if req.tty {
            return self.spawn_pty_process(execution, req);
        }
        let mut command = self
            .build_command(execution, &req)
            .context(ProcessNotStarted)?;
        command.stdout(if req.capture.stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        command.stderr(if req.capture.stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let child = command.spawn().context("failed to spawn process")?;
        let process_group_id = {
            #[cfg(unix)]
            let pgid = child.id().map(|id| ProcessGroupId { pid: id });
            #[cfg(not(unix))]
            let pgid = None;
            pgid
        };
        Ok(Box::new(LocalRunningProcess {
            child,
            process_group_id,
        }))
    }
}

#[async_trait]
impl FileHost for LocalSystem {
    async fn read(&self, execution: &EffectiveExecution, path: &str) -> Result<FileRead> {
        let view = &execution.workspace;
        let resolved = view.resolve_read_path(path)?;
        let content = fs::read_to_string(&resolved)
            .await
            .with_context(|| format!("failed to read {}", resolved.display()))?;
        Ok(FileRead {
            path: resolved,
            content,
        })
    }

    async fn write(
        &self,
        execution: &EffectiveExecution,
        path: &str,
        content: FileContent,
        opts: WriteOptions,
    ) -> Result<()> {
        let view = &execution.workspace;
        let resolved = view.resolve_path(path)?;
        if opts.create_parents {
            if let Some(parent) = resolved.parent() {
                fs::create_dir_all(parent).await?;
            }
        }
        match content {
            FileContent::Text(text) => fs::write(&resolved, text.as_bytes()).await?,
            FileContent::Bytes(bytes) => fs::write(&resolved, bytes).await?,
        }
        Ok(())
    }

    async fn edit(
        &self,
        execution: &EffectiveExecution,
        path: &str,
        old_string: &str,
        new_string: &str,
        opts: EditOptions,
    ) -> Result<()> {
        let view = &execution.workspace;
        let resolved = view.resolve_path(path)?;
        let content = fs::read_to_string(&resolved)
            .await
            .with_context(|| format!("failed to read {}", resolved.display()))?;
        let matches = content.match_indices(old_string).count();
        if matches == 0 {
            return Err(anyhow!("old_string not found in {}", resolved.display()));
        }
        if matches > 1 && !opts.replace_all {
            return Err(anyhow!(
                "old_string is not unique in {}; use replace_all or a more specific old_string",
                resolved.display()
            ));
        }
        let updated = if opts.replace_all {
            content.replace(old_string, new_string)
        } else {
            content.replacen(old_string, new_string, 1)
        };
        fs::write(&resolved, updated.as_bytes())
            .await
            .with_context(|| format!("failed to write {}", resolved.display()))?;
        Ok(())
    }

    async fn list(
        &self,
        execution: &EffectiveExecution,
        path: Option<&str>,
    ) -> Result<Vec<DirEntry>> {
        let view = &execution.workspace;
        let resolved = view.resolve_optional_path(path)?;
        let mut entries = fs::read_dir(&resolved)
            .await
            .with_context(|| format!("failed to list {}", resolved.display()))?;
        let mut results = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let metadata = entry.metadata().await?;
            results.push(DirEntry {
                path: entry.path(),
                is_dir: metadata.is_dir(),
            });
        }
        Ok(results)
    }

    async fn create_dir_all(&self, execution: &EffectiveExecution, path: &Path) -> Result<()> {
        let view = &execution.workspace;
        let resolved = self.resolve_existing_path(view, path)?;
        fs::create_dir_all(&resolved)
            .await
            .with_context(|| format!("failed to create {}", resolved.display()))
    }

    async fn remove(
        &self,
        execution: &EffectiveExecution,
        path: &str,
        opts: RemoveOptions,
    ) -> Result<()> {
        let view = &execution.workspace;
        let resolved = view.resolve_path(path)?;
        let metadata = fs::metadata(&resolved)
            .await
            .with_context(|| format!("failed to stat {}", resolved.display()))?;
        if metadata.is_dir() {
            if opts.recursive {
                fs::remove_dir_all(&resolved).await?;
            } else {
                fs::remove_dir(&resolved).await?;
            }
        } else {
            fs::remove_file(&resolved).await?;
        }
        Ok(())
    }

    async fn rename(&self, execution: &EffectiveExecution, from: &str, to: &str) -> Result<()> {
        let view = &execution.workspace;
        let source = view.resolve_path(from)?;
        let target = view.resolve_path(to)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).await?;
        }
        fs::rename(&source, &target).await.with_context(|| {
            format!(
                "failed to rename {} to {}",
                source.display(),
                target.display()
            )
        })
    }

    async fn stat(&self, execution: &EffectiveExecution, path: &str) -> Result<FileStat> {
        let view = &execution.workspace;
        let resolved = view.resolve_path(path)?;
        match fs::metadata(&resolved).await {
            Ok(metadata) => Ok(FileStat {
                path: resolved,
                exists: true,
                is_file: metadata.is_file(),
                is_dir: metadata.is_dir(),
                len: Some(metadata.len()),
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(FileStat {
                path: resolved,
                exists: false,
                is_file: false,
                is_dir: false,
                len: None,
            }),
            Err(err) => Err(err).with_context(|| format!("failed to stat {}", resolved.display())),
        }
    }
}

struct LocalRunningProcess {
    child: Child,
    #[cfg(unix)]
    process_group_id: Option<ProcessGroupId>,
}

struct LocalPtyRunningProcess {
    child: Arc<Mutex<Box<dyn portable_pty::Child + Send + Sync>>>,
    #[cfg(unix)]
    process_group_id: Option<ProcessGroupId>,
    killer: Arc<Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>>,
    stdout: Option<Box<dyn ProcessOutput>>,
    writer: Arc<Mutex<Option<Box<dyn std::io::Write + Send>>>>,
    exit_state: Arc<Mutex<Option<std::result::Result<RunningProcessExitStatus, String>>>>,
    exit_notify: Arc<Notify>,
}

#[async_trait]
impl RunningProcess for LocalRunningProcess {
    fn registered_group_probe(
        &self,
    ) -> Option<Arc<dyn super::process::RegisteredProcessGroupProbe>> {
        #[cfg(unix)]
        {
            self.process_group_id.as_ref().map(|id| {
                Arc::new(LocalRegisteredProcessGroupProbe {
                    frozen_pgid: id.pid,
                }) as Arc<dyn super::process::RegisteredProcessGroupProbe>
            })
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
    fn id(&self) -> String {
        self.child
            .id()
            .map(|id| id.to_string())
            .unwrap_or_else(|| "unknown".to_string())
    }

    fn take_stdout(&mut self) -> Option<Box<dyn ProcessOutput>> {
        self.child
            .stdout
            .take()
            .map(|stdout| Box::new(stdout) as Box<dyn ProcessOutput>)
    }

    fn take_stderr(&mut self) -> Option<Box<dyn ProcessOutput>> {
        self.child
            .stderr
            .take()
            .map(|stderr| Box::new(stderr) as Box<dyn ProcessOutput>)
    }

    fn take_stdin(&mut self) -> Option<Box<dyn AsyncWrite + Send + Unpin>> {
        self.child
            .stdin
            .take()
            .map(|stdin| Box::new(stdin) as Box<dyn AsyncWrite + Send + Unpin>)
    }

    async fn write_stdin(&mut self, data: &[u8]) -> Result<()> {
        let stdin = self
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("process stdin is not available"))?;
        stdin
            .write_all(data)
            .await
            .context("failed to write to process stdin")?;
        stdin.flush().await.context("failed to flush process stdin")
    }

    async fn wait(&mut self) -> Result<RunningProcessExitStatus> {
        self.child
            .wait()
            .await
            .context("failed to wait for process")
            .map(Into::into)
    }

    async fn try_status(&mut self) -> Result<Option<RunningProcessExitStatus>> {
        self.child
            .try_wait()
            .context("failed to query process status")
            .map(|status| status.map(Into::into))
    }

    async fn stop(&mut self, signal: StopSignal) -> Result<()> {
        #[cfg(unix)]
        if let Some(ref pgid) = self.process_group_id {
            return LocalSystem::stop_process_group(pgid.pid, signal).await;
        }
        #[cfg(unix)]
        {
            self.child.start_kill().context("failed to stop process")
        }
        #[cfg(windows)]
        self.child.start_kill().context("failed to stop process")
    }
}

#[async_trait]
impl RunningProcess for LocalPtyRunningProcess {
    fn registered_group_probe(
        &self,
    ) -> Option<Arc<dyn super::process::RegisteredProcessGroupProbe>> {
        #[cfg(unix)]
        {
            self.process_group_id.as_ref().map(|id| {
                Arc::new(LocalRegisteredProcessGroupProbe {
                    frozen_pgid: id.pid,
                }) as Arc<dyn super::process::RegisteredProcessGroupProbe>
            })
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
    fn id(&self) -> String {
        self.child
            .lock()
            .ok()
            .and_then(|child| child.process_id())
            .map(|id| id.to_string())
            .unwrap_or_else(|| "unknown".to_string())
    }

    fn take_stdout(&mut self) -> Option<Box<dyn ProcessOutput>> {
        self.stdout.take()
    }

    fn take_stderr(&mut self) -> Option<Box<dyn ProcessOutput>> {
        None
    }

    async fn write_stdin(&mut self, data: &[u8]) -> Result<()> {
        let writer = Arc::clone(&self.writer);
        let data = data.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut guard = writer
                .lock()
                .map_err(|_| anyhow!("failed to lock pty writer"))?;
            let writer = guard
                .as_mut()
                .ok_or_else(|| anyhow!("process stdin is not available"))?;
            use std::io::Write as _;
            writer
                .write_all(&data)
                .context("failed to write to pty stdin")?;
            writer.flush().context("failed to flush pty stdin")
        })
        .await
        .context("pty stdin writer task failed")?
    }

    async fn wait(&mut self) -> Result<RunningProcessExitStatus> {
        loop {
            if let Some(result) = cached_exit_status(&self.exit_state)? {
                return result;
            }
            self.exit_notify.notified().await;
        }
    }

    async fn try_status(&mut self) -> Result<Option<RunningProcessExitStatus>> {
        cached_exit_status(&self.exit_state).and_then(Option::transpose)
    }

    async fn stop(&mut self, signal: StopSignal) -> Result<()> {
        #[cfg(unix)]
        if let Some(ref pgid) = self.process_group_id {
            return LocalSystem::stop_process_group(pgid.pid, signal).await;
        }
        #[cfg(unix)]
        {
            let killer = Arc::clone(&self.killer);
            tokio::task::spawn_blocking(move || {
                let mut killer = killer
                    .lock()
                    .map_err(|_| anyhow!("failed to lock pty killer"))?;
                killer.kill().context("failed to stop pty process")
            })
            .await
            .context("pty stop task failed")?
        }
        #[cfg(windows)]
        {
            let killer = Arc::clone(&self.killer);
            tokio::task::spawn_blocking(move || {
                let mut killer = killer
                    .lock()
                    .map_err(|_| anyhow!("failed to lock pty killer"))?;
                killer.kill().context("failed to stop pty process")
            })
            .await
            .context("pty stop task failed")?
        }
    }
}

impl From<portable_pty::ExitStatus> for RunningProcessExitStatus {
    fn from(status: portable_pty::ExitStatus) -> Self {
        if let Some(signal) = status.signal() {
            Self::new(None, Some(signal.to_string()))
        } else {
            Self::new(Some(status.exit_code() as i32), None)
        }
    }
}

fn cached_exit_status(
    exit_state: &Arc<Mutex<Option<std::result::Result<RunningProcessExitStatus, String>>>>,
) -> Result<Option<Result<RunningProcessExitStatus>>> {
    let guard = exit_state
        .lock()
        .map_err(|_| anyhow!("failed to lock pty exit state"))?;
    Ok(guard.as_ref().map(|result| match result {
        Ok(status) => Ok(status.clone()),
        Err(err) => Err(anyhow!(err.clone())),
    }))
}

fn default_shell_program() -> String {
    if let Ok(shell) = std::env::var("SHELL") {
        if shell.contains("bash") {
            return "bash".to_string();
        }
        if shell.contains("zsh") {
            return "zsh".to_string();
        }
        if shell.contains("sh") {
            return "sh".to_string();
        }
    }
    "sh".to_string()
}

fn stdio(spec: StdioSpec) -> Stdio {
    match spec {
        StdioSpec::Null => Stdio::null(),
        StdioSpec::Inherit => Stdio::inherit(),
        StdioSpec::Piped => Stdio::piped(),
    }
}

fn pipe_process_output(reader: Box<dyn std::io::Read + Send>) -> Box<dyn ProcessOutput> {
    let (mut writer, reader_stream) = tokio::io::duplex(8 * 1024);
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(8);
    tokio::task::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if writer.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
    tokio::task::spawn_blocking(move || {
        let mut reader = reader;
        let mut buffer = [0u8; 4096];
        loop {
            let read = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => break,
            };
            if tx.blocking_send(buffer[..read].to_vec()).is_err() {
                break;
            }
        }
    });
    Box::new(reader_stream)
}

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
mod registered_process_group_tests;
