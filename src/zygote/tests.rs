// =================================================================================================

#[cfg(feature = "autoInit")]
mod autoInit
{
  use crate::ffi;
  use crate::ffi::errors::FFIError;
  use crate::ffi::scope::FFIScope;
  use crate::platform::{platformExt, LibmPath};
  // ===============================================================================================
  
  /// The headline guarantee of this crate: a real `SIGSEGV` inside an
  /// isolated `Zygote clone` must surface as `Err`, never take down the process
  /// running this test. Uses `examples/isolation/crash.c`, built by
  /// `build.rs` for every `cargo build`/`cargo test`, not just `cargo run
  /// --example isolation`.
  #[test]
  fn segfaultIsIsolated() -> ()
  {
    let result: Result<(), FFIError> = ffi!(|scope| {
      scope.addSearchPath("examples/isolation");
      let lib: Library = scope.load(platformExt!("libcrash"))?;
      lib.call("triggerSegfault").void()
    });
  
    let err: FFIError =
      result.expect_err("a segfaulting `Zygote clone` must not report success");
    assert!(
      matches!(err, FFIError::ZygoteCommunicationFailed(_)),
      "unexpected error: {err:?}"
    );
  }
  
  /// Same guarantee for `abort()` (`SIGABRT`) — a different signal, same boundary.
  #[test]
  fn abortIsIsolated() -> ()
  {
    let result: Result<(), FFIError> = ffi!(|scope| {
      scope.addSearchPath("examples/isolation");
      let lib: Library = scope.load(platformExt!("libcrash"))?;
      lib.call("triggerAbort").void()
    });
  
    let err: FFIError =
      result.expect_err("an aborting `Zygote clone` must not report success");
    assert!(
      matches!(err, FFIError::ZygoteCommunicationFailed(_)),
      "unexpected error: {err:?}"
    );
  }
  
  /// A crashed `Zygote clone` must not affect the `Main zygote`: a completely
  /// unrelated `ffi!` block right after still succeeds. Each `ffi!` forks
  /// its own fresh `Zygote clone` from the always-alive `Main zygote` — a crashed
  /// `Zygote clone` never touches the `Main zygote` itself, so this needs no
  /// supervisor-restart delay to be meaningful.
  #[test]
  fn runtimeSurvivesAfterCrash() -> ()
  {
    let crashed: Result<(), FFIError> = ffi!(|scope| {
      scope.addSearchPath("examples/isolation");
      let lib: Library = scope.load(platformExt!("libcrash"))?;
      lib.call("triggerAbort").void()
    });
    assert!(crashed.is_err(), "sanity check: the setup call should have crashed");
  
    let result: f64 = ffi!(|scope| {
      let libm: Library = scope.load(LibmPath)?;
      libm.call("sqrt").arg::<f64>(16.0).result()
    })
    .expect("runtime should survive a crashed `Zygote clone`");
  
    assert!((result - 4.0).abs() < f64::EPSILON);
  }
  
  // ===============================================================================================
  
  /// Repeated sequential `ffi!` blocks stress the control plane:
  /// each iteration does `SpawnClone` → `IPC bootstrap` → `drop`/`kill`.
  /// This is the minimal regression for the `IPC` race that previously
  /// appeared only under high test volume (many independent `Zygote clone`s
  /// from one `Main zygote` in a single process).
  #[test]
  fn sequentialCloneStress() -> ()
  {
    const Iterations: usize = 50;
  
    for i in 0..Iterations
    {
      let result: f64 = ffi!(|scope| {
        let libm: Library = scope.load(LibmPath)?;
        libm.call("sqrt").arg::<f64>(4.0).result()
      })
      .unwrap_or_else(|e| {
        panic!("sequential `Zygote clone` stress failed on iteration {i}: {e}")
      });
  
      assert!(
        (result - 2.0).abs() < f64::EPSILON,
        "unexpected sqrt result on iteration {i}"
      );
    }
  }
  
  /// Concurrent `ffi!` from several threads is the scenario that
  /// exposed the original `Darwin IPC` bug (dead `FD` / `Bogus destination port`
  /// under parallel `SpawnClone`). Channels are created after `fork` and
  /// handed over via `IpcOneShotServer`; this test keeps pressure on that
  /// path so a regression cannot hide behind sequential-only runs.
  #[test]
  fn concurrentCloneStress() -> ()
  {
    use std::thread;
  
    const Threads: usize = 8;
    const PerThread: usize = 20;
  
    let handles: Vec<thread::JoinHandle<()>> = (0..Threads)
      .map(|t| {
        thread::spawn(move || {
          for i in 0..PerThread
          {
            let result: f64 = ffi!(|scope| {
              let libm: Library = scope.load(LibmPath)?;
              libm.call("sqrt").arg::<f64>(4.0).result()
            })
            .unwrap_or_else(|e| {
              panic!("concurrent `Zygote clone` stress failed on thread {t} iteration {i}: {e}")
            });
  
            assert!(
              (result - 2.0).abs() < f64::EPSILON,
              "unexpected sqrt result on thread {t} iteration {i}"
            );
          }
        })
      })
      .collect();
  
    for handle in handles {
      handle.join().expect("concurrent `Zygote clone` stress thread panicked");
    }
  }
  
  /// Pure `create`/`drop` of `Zygote clone`s without any FFI call.
  /// Isolates the control-plane path (`SpawnClone` + `channel`
  /// `bootstrap` + `kill`) from library loading and `libffi` work.
  #[test]
  fn rapidCloneCreateDrop() -> ()
  {
    const Iterations: usize = 100;
  
    for i in 0..Iterations
    {
      let zygote: crate::zygote::ClonedZygote = crate::zygote::ClonedZygote::getMeClone()
        .unwrap_or_else(|e| panic!("getMeClone failed on iteration {i}: {e}"));
      drop(zygote);
    }
  }
  
  // ===============================================================================================
  
  /// Helper for [`envMarkerDecidesTheZygoteRole`]: prints a marker and finishes
  /// normally — it must run only in a regular host process.
  #[test]
  fn regularHostMarker() -> ()
  {
    println!("chillffiRegularHost");
  }
  
  /// The `Main zygote` role is decided by the env marker alone:
  /// the arguments of the host are not inspected at all.
  #[test]
  fn envMarkerDecidesTheZygoteRole() -> ()
  {
    let exe: std::path::PathBuf = std::env::current_exe().unwrap();
  
    // 1. The marker alone puts the process into the `Main zygote` role: it never
    //    reaches the test body and fails to connect to a non-existent server.
    let marked: std::process::Output = std::process::Command::new(&exe)
      .args(["--exact", "zygote::tests::autoInit::regularHostMarker", "--nocapture"])
      .env(crate::platform::ipc::ZygoteEnv, "no-such-bootstrap-server")
      .output()
      .unwrap();
  
    assert!(
      !marked.status.success(),
      "a marked process must enter the `Main zygote` role, not run the test"
    );
    assert!(
      !String::from_utf8_lossy(&marked.stdout).contains("chillffiRegularHost"),
      "a marked process must not reach the test body"
    );
  
    // 2. Without the marker the process stays a regular host, whatever
    //    its arguments are (`__zygote` was the flag of the former `argv` scheme).
    let stray: std::process::Output = std::process::Command::new(&exe)
      .args(["--exact", "zygote::tests::autoInit::regularHostMarker", "--nocapture"])
      .arg("__zygote")
      .output()
      .unwrap();
  
    assert!(
      stray.status.success(),
      "a stray `__zygote` in the arguments must not disturb a regular host"
    );
    assert!(
      String::from_utf8_lossy(&stray.stdout).contains("chillffiRegularHost"),
      "the host must run the test normally"
    );
  }

  // ===============================================================================================
  
  /// `sqrt(4.0)` through the zygote clone of the given scope.
  fn sqrtIn(scope: &FFIScope) -> Result<f64, FFIError>
  {
    scope.scope().load(LibmPath)?.call("sqrt").arg::<f64>(4.0).result()
  }
  
  /// `FFIScope` held across `.await` on a single-threaded runtime: the future
  /// never leaves its thread, so the `thread_local!` zygote stack it was
  /// entered on stays the right one.
  #[test]
  fn scopeAcrossAwaitOnCurrentThread() -> ()
  {
    let runtime: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread()
      .build()
      .expect("tokio runtime");
  
    let (before, after): (f64, f64) = runtime
      .block_on(async {
        let scope: FFIScope = FFIScope::enter()?;
        let before: f64 = sqrtIn(&scope)?;
        tokio::task::yield_now().await;
        let after: f64 = sqrtIn(&scope)?;
        Ok::<_, FFIError>((before, after))
      })
      .expect("FFI call failed");
  
    assert_eq!(before, 2.0);
    assert_eq!(after, 2.0);
  }
  
  /// `tokio::spawn` on a multi-threaded runtime (the future must be `Send`):
  /// the scope lives and dies inside one poll, never across an `.await`, so
  /// every task may be resumed on any worker thread.
  #[test]
  fn scopeInsideOnePollOnMultiThread() -> ()
  {
    const Tasks: usize = 32;
  
    let runtime: tokio::runtime::Runtime = tokio::runtime::Builder::new_multi_thread()
      .worker_threads(4)
      .build()
      .expect("tokio runtime");
  
    let results: Vec<f64> = runtime.block_on(async {
      let handles: Vec<_> = (0..Tasks)
        .map(|_| {
          tokio::spawn(async {
            let value: f64 = {
              let scope: FFIScope = FFIScope::enter()?;
              sqrtIn(&scope)?
            };
            tokio::task::yield_now().await;
            Ok::<_, FFIError>(value)
          })
        })
        .collect();
  
      let mut results: Vec<f64> = Vec::with_capacity(Tasks);
      for handle in handles
      {
        results.push(handle.await.expect("task panicked").expect("FFI call failed"));
      }
      results
    });
  
    assert!(results.iter().all(|value| *value == 2.0));
  }

  // ===============================================================================================
}

// =================================================================================================

#[cfg(not(feature = "autoInit"))]
mod noAutoInit
{
  /// `init(Some(dead command))` must return an error, not hang:
  /// the command starts and exits without reporting readiness.
  #[test]
  fn initWithDeadCommandReturnsError() -> ()
  {
    let exe: std::path::PathBuf = std::env::current_exe().unwrap();
    let error: std::io::Error = crate::init(Some((
      exe.into_os_string(),
      vec![
        std::ffi::OsString::from("--exact"),
        std::ffi::OsString::from("no-such-test"),
        std::ffi::OsString::from("--quiet"),
      ],
    )))
    .expect_err("init with a dead command must return an error");
  
    assert!(
      error.to_string().contains("exited before it was ready"),
      "unexpected error: {error}"
    );
  }
}

// =================================================================================================
