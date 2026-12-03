use crate::{ContextInterface, InitError};
use raw_window_handle::HasDisplayHandle;

#[cfg(all(
    feature = "wayland",
    not(any(
        target_os = "android",
        target_vendor = "apple",
        target_os = "redox",
        target_family = "wasm",
        target_os = "windows"
    ))
))]
pub(crate) mod wayland;
#[cfg(all(
    feature = "x11",
    not(any(
        target_os = "android",
        target_vendor = "apple",
        target_os = "redox",
        target_family = "wasm",
        target_os = "windows"
    ))
))]
pub(crate) mod x11;

impl<D: HasDisplayHandle> ContextInterface<D> for D {
    fn new(display: D) -> Result<Self, InitError<D>> {
        Ok(display)
    }
}
