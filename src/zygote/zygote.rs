//! Zygote process orchestration.
//!
//! Platform-neutral glue over [`ipc::Transport`]:
//! 1. spawns the `Main zygote` ([`initZygote`]),
//! 2. on entry into the zygote process — enters the platform's control
//!    loop ([`runAsZygoteNamed`]),
//! 3. supervises the `Main zygote` from a separate thread
//!    ([`supervisorLoop`]),
//! 4. hands out clone handles to callers via [`ClonedZygote::getMeClone`].
//!
//! All `IPC` details are hidden behind the [`ipc::Transport`] trait.
// =================================================================================================
use crate::platform::ipc::{FFIRequest, FFIResponse};
use crate::ffi::errors::FFIError;
use crate::platform::ipc::{RuntimeSide as RuntimeSideTrait, Transport as TransportTrait};
use crate::platform::ipc::ZygoteFlag;
use crate::platform::low;
use parking_lot::{Mutex, MutexGuard};
use std::cell::RefCell;
use std::env;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::thread;
// =================================================================================================

#[cfg(target_os = "linux")]
use crate::platform::ipc::linux as ipc;
#[cfg(target_os = "macos")]
use crate::platform::ipc::macos as ipc;
#[cfg(windows)]
use crate::platform::ipc::windows as ipc;

#[cfg(windows)]
pub use crate::platform::ipc::windows::runAsClone;
#[cfg(windows)]
use crate::platform::ipc::windows::CloneFlag;

// =================================================================================================

/* todo
    There are several possible directions for improvements and experiments:
    1. Pair work. The idea is simple - there is 1 zygote for cloning and 2 of its clones.
       Essentially, this is a pool of cloned zygotes. So there would be 3 of them in total.
       Basically, while one is working, another one is ready to take the hit right after it.
       This should significantly reduce the load in tasks where FFIs go one after another.
    1.1.
       (By the way, for restarting the `Main zygote` this is very important —
       you don't have to create a new dirty one, and if one died — you can quickly clone
       a duplicate through `fork()` for duplication).
    2. Dynamic zygote warming. The idea is also simple - depending on the load,
       we increase or decrease the number of cloned zygotes.
       This can be done using different algorithms.
    3. Splitting the `Runtime` into 2 parts - where the `Main zygote` as a process initially
       will not even see the main `Runtime`. Something like 2 programs inside one.
       But making 2 programs is not a great approach - there needs to be a single file.
       This can be implemented in different ways. The idea is simple -
       even if the `Main zygote` does not use `Runtime` instructions,
       it still declares them and they exist inside,
       although they will never be used.
       In some way, `exec()` and `ctor` solve this, but this solution fully solves it.
*/

// =================================================================================================

/// `Runtime`-side handle to the `Main zygote`.
/// 
/// Wraps the platform-specific handle (which already owns 
/// the child process — its `Drop` calls `process.kill()`).
struct ZygoteHandle
{
  /// Platform-specific handle to the `Main zygote`.
  pub inner: ipc::ZygoteHandle
}

impl ZygoteHandle
{
  /// `PID` of the `Main zygote` (used by the supervisor).
  pub fn pid(&self) -> u32
  {
    self.inner.base.process.id()
  }
}

/// Custom command used to launch the `Main zygote`.
/// 
/// The `bootstrap` server name is appended as the last argument.
static ZygoteLaunch: OnceLock<(std::ffi::OsString, Vec<std::ffi::OsString>)> = OnceLock::new();

/// Builds the launch `Command` of the `Main zygote`: either the custom host
/// command ([`ZygoteLaunch`]) or the fallback `re-exec` of the current
/// executable with [`ZygoteFlag`].
///
/// Single place for every platform backend — the `bootstrap` server name
/// is appended by the caller as the last argument.
pub fn zygoteCommand() -> io::Result<Command>
{
  match ZygoteLaunch.get()
  {
    Some((program, args)) =>
    {
      let mut command: Command = Command::new(program);
      command.args(args);
      command.arg(ZygoteFlag);
      Ok(command)
    }
    None =>
    {
      let currentExe: PathBuf = env::current_exe()?;
      // todo Might fail if the path to the executable file
      //  is too long or there are no permissions?
      let mut command: Command = Command::new(currentExe);
      command.arg(ZygoteFlag);
      Ok(command)
    }
  }
}

/// Global state of the active zygote with synchronized access.
static ZygoteState: OnceLock<Mutex<ZygoteHandle>> = OnceLock::new();

// =================================================================================================

/// RAII handle for a separate zygote clone process.
pub struct ClonedZygote
{
  /// Process `PID`.
  pub pid: u32,

  /// Platform-specific `Runtime`-side data endpoint.
  pub(super) data: ipc::RuntimeSide
}

impl ClonedZygote
{
  /// Requests a clone from the `Main zygote` and returns its RAII handle.
  /// 
  /// Does not create the `Main zygote`: if it does not exist yet, the call
  /// fails — see [`init`].
  pub fn getMeClone() -> Result<Self, FFIError>
  {
    let mutex: &Mutex<ZygoteHandle> = ZygoteState.get().ok_or_else(|| {
      FFIError::ZygoteNotInitialized(
        "call `chillffi::init()` at startup (the `autoInit` feature does it before `main`)"
          .to_string()
      )
    })?;
    let guard: MutexGuard<ZygoteHandle> = mutex.lock();

    let bootstrap: ipc::Bootstrap =
      <ipc::Transport as TransportTrait>::sendSpawnClone(
        &guard.inner
      )
      .map_err(|e| {
        io::Error::new(
          io::ErrorKind::BrokenPipe,
          format!("SpawnClone failed: {e}")
        )
      })?;

    let pid: u32 =
      <ipc::Transport as TransportTrait>::bootstrapPid(
        &bootstrap
      );

    if pid == 0
    {
      drop(guard);
      return Err(FFIError::Other(
        "Main zygote failed to create a clone (pid=0)".to_string()
      ));
    }

    let data: ipc::RuntimeSide =
      <ipc::Transport as TransportTrait>::runtimeConnect(
        bootstrap
      )?;

    Ok(Self { pid, data })
  }

  /// FFI call inside a specific clone.
  pub(crate) fn call(&self, request: FFIRequest) -> Result<FFIResponse, String>
  {
    self.data.send(request)?;
    self.data.recv()
  }
}

impl Drop for ClonedZygote
{
  /// When `drop()` is called, the clone is immediately killed,
  /// the `Main zygote` is not affected.
  fn drop(&mut self) -> ()
  {
    low::killProcess(self.pid);
  }
}

// =================================================================================================

thread_local! {
  /// Zygote stack: each entry into ffi!{} puts a new zygote on top of the stack.
  pub static ZygoteStack: RefCell<Vec<ClonedZygote>> = const { RefCell::new(Vec::new()) };
}

/// RAII guard of the active zygote in the current thread's stack.
pub struct ZygoteGuard;

impl ZygoteGuard
{
  /// Adds a zygote to the stack and returns a guard for its lifetime.
  pub fn enter(zygote: ClonedZygote) -> Self
  {
    ZygoteStack.with(|stack| {
      stack.borrow_mut().push(zygote);
    });
    Self
  }
}

impl Drop for ZygoteGuard
{
  /// Removes exactly this zygote from the stack,
  /// and Rust automatically calls its `drop()`, killing the process.
  fn drop(&mut self) -> ()
  {
    ZygoteStack.with(|stack| {
      stack.borrow_mut().pop();
    });
  }
}

// =================================================================================================

/// Entry of the `Main zygote` when the `bootstrap` name is passed explicitly (`cdylib` hosts).
///
/// Entered only from [`dispatchZygoteArgv`]: under `autoInit` from the `ctor`
/// entrypoint, otherwise from [`init`] — for a port, `init` runs again in the
/// process started by its own launch command.
fn runAsZygoteNamed(serverName: String) -> !
{
  <ipc::Transport as TransportTrait>::zygoteControlLoop(Some(serverName))
}

/// Creates the `Main zygote`: spawns it and starts the supervisor.
///
/// With the `autoInit` feature the `#[ctor]` entrypoint calls it before
/// `main()`.
/// 
/// Without the `autoInit` feature it is called by [`init`], always right
/// after [`dispatchZygoteArgv`]: the earlier it runs, the cleaner the
/// process image the zygote inherits. Returns an error if the zygote is
/// already initialized.
fn initZygote() -> io::Result<()>
{
  let inner: ipc::ZygoteHandle =
    <ipc::Transport as TransportTrait>::spawnZygote()?;

  let handle: ZygoteHandle = ZygoteHandle { inner };
  ZygoteState
    .set(Mutex::new(handle))
    .map_err(|_| {
      io::Error::new(io::ErrorKind::AlreadyExists, "Zygote already initialized")
    })?;
  thread::spawn(supervisorLoop);
  Ok(())
}

// =================================================================================================

/// The single entry point of a host without `autoInit`.
///
/// Call it as early as possible (the first line of `main`, or the module
/// import in a port). In a process re-executed as the `Main zygote` it never
/// returns; in a host it creates the `Main zygote`. Repeated calls are harmless.
///
/// `launch`: command that raises the `Main zygote` (the `bootstrap` name is
/// appended last); `None` — `re-exec` of the current executable.
pub fn init(launch: Option<(std::ffi::OsString, Vec<std::ffi::OsString>)>) -> io::Result<()>
{
  if let Some(command) = launch {
    let _: Result<(), _> = ZygoteLaunch.set(command);
  }

  dispatchZygoteArgv();

  if ZygoteState.get().is_some() {
    return Ok(());
  }
  initZygote()
}

// =================================================================================================

/// Checks `argv` and enters the `zygote` role if this process was re-executed
/// as one: `ZygoteFlag` followed by the `bootstrap` server name →
/// `runAsZygoteNamed` (never returns); a bare `ZygoteFlag` without a name
/// cannot happen without manual interference, so the process exits.
/// 
/// On Windows the legacy `CloneFlag` `re-exec` path is handled as well.
/// Returns normally only in a regular host process.
///
/// Two callers:
/// - the `ctor` entrypoint (`autoInit` feature) — runs it before `main()`;
/// - [`init`] (`autoInit` disabled) — the first line of the host's `main()`.
fn dispatchZygoteArgv() -> ()
{
  // The core builds the command itself: `<launch...> ZygoteFlag <name>` —
  // the flag is always the second-to-last argument, the name is the last.
  let args: Vec<std::ffi::OsString> = env::args_os().collect();
  if args.len() >= 3 && args[args.len() - 2] == ZygoteFlag
  {
    let name: String = args[args.len() - 1].to_string_lossy().into_owned();
    runAsZygoteNamed(name);
  }

  #[cfg(windows)]
  if args.get(1).is_some_and(|arg| arg == CloneFlag) {
    runAsClone();
  }
}

// =================================================================================================

/// Single entry point for zygote initialization in any binary (including tests).
/// Checks whether the process is running as a zygote; if so — switches to daemon mode,
/// otherwise — initializes the parent side.
#[cfg(feature = "autoInit")]
#[ctor::ctor(unsafe)]
fn zygoteEntrypoint() -> ()
{
  dispatchZygoteArgv();

  // Do this once to start the `Main zygote`.
  initZygote().expect("Failed to setup zygote");
}

// =================================================================================================

/// Supervisor: blocks on the death of the current zygote (`waitpid` /
/// `WaitForSingleObject` under the hood) and recreates it.
///
/// Separate thread — therefore [`ipc::Transport::spawnZygote`]
/// inside must go through `Command`, not `fork()`.
fn supervisorLoop() -> ()
{
  loop
  {
    let pidToWait: u32 = {
      let mutex: &Mutex<ZygoteHandle> = match ZygoteState.get()
      {
        Some(m) => m,
        None => return
      };
      mutex.lock().pid()
    };

    low::waitProcess(pidToWait);

    let mutex: &Mutex<ZygoteHandle> = ZygoteState.get().unwrap();
    let mut guard: MutexGuard<ZygoteHandle> = mutex.lock();
    if guard.pid() == pidToWait // Not recreated in parallel yet through `call()`.
    {
      match initZygoteInner()
      {
        Ok(newHandle) =>
        {
          *guard = newHandle;
        }
        Err(_) =>
        {
          drop(guard);
          thread::sleep(std::time::Duration::from_millis(200));
        }
      }
    }
    
    //
  }
}

/// Re-spawns the `Main zygote` without re-initializing the [`ZygoteState`]
/// (used by the supervisor after a crash).
fn initZygoteInner() -> io::Result<ZygoteHandle>
{
  let inner: ipc::ZygoteHandle =
    <ipc::Transport as TransportTrait>::spawnZygote()?;
  Ok(ZygoteHandle { inner })
}

// =================================================================================================
