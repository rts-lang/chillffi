mod zygote;
pub use zygote::
{
  //
  ClonedZygote,
  ZygoteGuard,
  ZygoteStack,

  //
  init,

  //
  zygoteCommand
};
// =================================================================================================
#[cfg(all(test, feature = "autoInit"))]
mod tests;
// =================================================================================================
