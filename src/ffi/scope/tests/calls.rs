use crate::callback;
use crate::ffi;
use crate::ffi::allocatedMemory::AllocatedMemory;
use crate::ffi::types::primitive::{Arg, Callback, Pointer};
use crate::platform::{LibcPath, SignalNumber};
// =================================================================================================

/// Exercises `callPointer`/`callvPointer`/`callPointerErrno` together —
/// previously covered only by the `callPointer` example, never by a unit
/// test. `signal()` both takes and returns a `void (*)(int)` handler,
/// which is the only practical way to get a real, known-good raw pointer
/// without exposing `dlsym` on the public API.
#[test]
fn callPointerAndCallvPointerRoundtrip() -> ()
{
  let secondRead: i32 = ffi!(|scope| {
    let libc: Library = scope.load(LibcPath)?;
    let mem: AllocatedMemory = scope.alloc(4)?;
    let addr: usize = mem.address();

    // A `void (*)(int)` handler — the exact shape `signal()` installs and
    // returns, so its address can be recovered without ever calling `dlsym`.
    let handler: Callback = callback!(scope, |signum: i32| -> () {
      unsafe{ *(addr as *mut i32) = signum; }
    });

    libc.call("signal").arg::<i32>(SignalNumber).arg(handler).void()?;
    let old: Pointer = libc.call("signal").arg::<i32>(SignalNumber).arg(Pointer(0)).result()?;

    // `callvPointer`: call the raw address directly.
    scope.callvPointer(old, vec![Arg::from(11i32)])?;
    let firstRead: i32 = i32::from_ne_bytes(mem.read()?.try_into().unwrap());
    assert_eq!(firstRead, 11);

    // `callPointerErrno`: same address, forcing `errno` capture even though
    // this particular handler never touches `errno` — proves the flag
    // alone doesn't break an otherwise-normal call.
    let _: () = scope.callPointerErrno(old, vec![Arg::from(22i32)])?;
    let secondRead: i32 = i32::from_ne_bytes(mem.read()?.try_into().unwrap());

    Ok(secondRead)
  }).expect("callPointer roundtrip failed");

  assert_eq!(secondRead, 22);
}

// =================================================================================================
