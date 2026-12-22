//! Unix implementation of the [`low`] layer.
// =================================================================================================
use std::ffi::c_void;
use crate::platform::low;
// =================================================================================================

/// Lets the kernel reap terminated `Zygote clone`s so the `Main zygote` never
/// accumulates zombies. Must only be called there — with `SIGCHLD` ignored
/// in the `Runtime`, `waitpid` in `supervisorLoop` would fail with `ECHILD`.
pub fn ignoreChildExits() -> ()
{
  unsafe{ libc::signal(libc::SIGCHLD, libc::SIG_IGN); }
}

/// A `Zygote clone` is a crash domain, not a cooperating peer — kill it outright.
pub fn killProcess(pid: low::ProcessId) -> ()
{
  unsafe{ libc::kill(pid as libc::pid_t, libc::SIGKILL); }
}

/// Reports to the `Runtime` that the `bootstrap` message has been sent.
///
/// `stdin` of the `Main zygote` is the write end of the readiness pipe (see
/// `ipc::spawnZygoteProcess`): one byte goes into it, then `stdin` is pointed
/// back to `/dev/null`, which also closes the pipe end, so nothing keeps it
/// open (neither the zygote nor the clones forked from it).
pub fn signalBootstrapReady() -> ()
{
  use std::fs::File;
  use std::io::Write;
  use std::mem::ManuallyDrop;
  use std::os::fd::{AsRawFd, FromRawFd};

  // Not owned here: `dup2` below replaces the descriptor, a drop would close it twice.
  let mut pipe: ManuallyDrop<File> = ManuallyDrop::new(unsafe{ File::from_raw_fd(0) });
  let _ = pipe.write_all(&[1]);

  if let Ok(null) = File::open("/dev/null")
  {
    unsafe{ libc::dup2(null.as_raw_fd(), 0); }
  }
}

/// Blocks until the process terminates.
pub fn waitProcess(pid: low::ProcessId) -> ()
{
  unsafe{ libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), 0); }
}

// =================================================================================================

/// Base load address of the module containing this function.
pub fn moduleBase() -> usize
{
  let mut info: libc::Dl_info = unsafe{ std::mem::zeroed() };
  unsafe{ libc::dladdr(moduleBase as *const () as *const c_void, &mut info) };
  info.dli_fbase as usize
}

// =================================================================================================

/// Reads `errno` of the calling thread.
pub fn readErrno() -> i32
{
  #[cfg(target_os = "linux")]
  { unsafe{ *libc::__errno_location() } }

  #[cfg(target_os = "macos")]
  { unsafe{ *libc::__error() } }

  #[cfg(not(any(target_os = "linux", target_os = "macos")))]
  { std::io::Error::last_os_error().raw_os_error().unwrap_or(0) }
}

// =================================================================================================

/// Plain `malloc`.
pub fn allocate(length: usize) -> *mut c_void
{
  unsafe{ libc::malloc(length) }
}

/// `posix_memalign`. `alignment` is already normalized to a power of two
/// no smaller than [`low::MinAlignment`].
pub fn allocateAligned(length: usize, alignment: usize) -> Result<*mut c_void, String>
{
  let mut pointer: *mut c_void = std::ptr::null_mut();
  let code: i32 = unsafe{ libc::posix_memalign(&mut pointer, alignment, length) };
  if code != 0
  {
    return Err(format!("posix_memalign failed with code {}", code));
  }
  Ok(pointer)
}

/// `free` — valid for pointers from both [`allocate`] and [`allocateAligned`].
pub fn deallocate(pointer: *mut c_void) -> ()
{
  unsafe{ libc::free(pointer) };
}

// =================================================================================================
