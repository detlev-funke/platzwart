//! Per-thread COM initialization for shell calls.

use std::ptr;

use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};

/// Membership of the current thread in a COM apartment, entered on first use
/// and left when the thread exits.
struct Apartment {
    /// Whether our `CoInitializeEx` succeeded (`S_OK` or `S_FALSE`) and must
    /// be balanced by `CoUninitialize`.
    must_uninitialize: bool,
}

impl Apartment {
    fn enter() -> Self {
        // The shell wants a single-threaded apartment. If the thread is
        // already initialized as STA this returns S_FALSE (and still has to be
        // balanced); if it is already in the MTA it fails with
        // RPC_E_CHANGED_MODE and we simply use the MTA.
        let flags = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
        // SAFETY: the reserved pointer must be null; the call only affects the
        // calling thread.
        let hr = unsafe { CoInitializeEx(ptr::null(), flags) };
        Self {
            must_uninitialize: hr >= 0,
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.must_uninitialize {
            // SAFETY: balances the successful `CoInitializeEx` in `enter`;
            // thread-local destructors run on the thread that created them.
            unsafe { CoUninitialize() };
        }
    }
}

thread_local! {
    static APARTMENT: Apartment = Apartment::enter();
}

/// Makes sure COM is initialized on the calling thread (once per thread).
pub(super) fn ensure_initialized() {
    // `try_with` fails only while the thread is being torn down; the shell
    // call that follows then runs without our initialization and reports its
    // own failure.
    let _ = APARTMENT.try_with(|_| ());
}
