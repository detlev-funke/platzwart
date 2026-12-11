//! Computers that announce SMB on the local network (Bonjour, `_smb._tcp`),
//! as the Finder's "Network" lists them: browsed and resolved to their host
//! names with the system's DNS-SD API (`dns_sd.h`, in libSystem) – not by
//! reading what `dns-sd` prints, which its manual calls subject to change.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::time::{Duration, Instant};

type ServiceRef = *mut c_void;
type Flags = u32;
type ErrorType = i32;

/// `kDNSServiceFlagsAdd`: the service came (else it went).
const FLAG_ADD: Flags = 0x2;
/// `kDNSServiceErr_NoError`.
const NO_ERROR: ErrorType = 0;

type BrowseReply = extern "C" fn(ServiceRef, Flags, u32, ErrorType, *const c_char, *const c_char, *const c_char, *mut c_void);
type ResolveReply = extern "C" fn(ServiceRef, Flags, u32, ErrorType, *const c_char, *const c_char, u16, u16, *const u8, *mut c_void);

unsafe extern "C" {
    fn DNSServiceBrowse(
        sd_ref: *mut ServiceRef,
        flags: Flags,
        interface: u32,
        regtype: *const c_char,
        domain: *const c_char,
        reply: BrowseReply,
        context: *mut c_void,
    ) -> ErrorType;
    fn DNSServiceResolve(
        sd_ref: *mut ServiceRef,
        flags: Flags,
        interface: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        reply: ResolveReply,
        context: *mut c_void,
    ) -> ErrorType;
    fn DNSServiceRefSockFD(sd_ref: ServiceRef) -> i32;
    fn DNSServiceProcessResult(sd_ref: ServiceRef) -> ErrorType;
    fn DNSServiceRefDeallocate(sd_ref: ServiceRef);
}

/// A service found: its name, type and domain, as resolving wants them.
#[derive(Clone, PartialEq, Eq)]
struct Service {
    name: CString,
    regtype: CString,
    domain: CString,
}

/// The host names (`nas.local`) of the computers announcing SMB, listened
/// for `wait`, each resolved within a second.
pub(super) fn smb_hosts(wait: Duration) -> Vec<String> {
    let services: RefCell<Vec<Service>> = RefCell::new(Vec::new());
    let mut sd_ref: ServiceRef = std::ptr::null_mut();
    // SAFETY: valid C strings, a reply of the declared type, and a context
    // that outlives the reference (deallocated in `run`, before `services`
    // goes); the reply only borrows it through the RefCell.
    let started = unsafe {
        DNSServiceBrowse(&mut sd_ref, 0, 0, c"_smb._tcp".as_ptr(), c"local.".as_ptr(), browsed, (&raw const services).cast_mut().cast())
    };
    if started != NO_ERROR || sd_ref.is_null() {
        return Vec::new();
    }
    run(sd_ref, wait, || false);
    let mut hosts: Vec<String> = Vec::new();
    for service in services.into_inner() {
        if let Some(host) = resolve(&service)
            && !hosts.iter().any(|known| known.eq_ignore_ascii_case(&host))
        {
            hosts.push(host);
        }
    }
    hosts
}

/// The host name a service is at.
fn resolve(service: &Service) -> Option<String> {
    let host: RefCell<Option<String>> = RefCell::new(None);
    let mut sd_ref: ServiceRef = std::ptr::null_mut();
    // SAFETY: as in `smb_hosts`.
    let started = unsafe {
        DNSServiceResolve(
            &mut sd_ref,
            0,
            0,
            service.name.as_ptr(),
            service.regtype.as_ptr(),
            service.domain.as_ptr(),
            resolved,
            (&raw const host).cast_mut().cast(),
        )
    };
    if started != NO_ERROR || sd_ref.is_null() {
        return None;
    }
    run(sd_ref, Duration::from_secs(1), || host.borrow().is_some());
    host.into_inner()
}

/// Hands the answers of `sd_ref` to its reply (on this thread) until
/// `wait` is over or `done` says so; then deallocates it.
fn run(sd_ref: ServiceRef, wait: Duration, done: impl Fn() -> bool) {
    let deadline = Instant::now() + wait;
    // SAFETY: a reference the API gave.
    let fd = unsafe { DNSServiceRefSockFD(sd_ref) };
    while fd >= 0 && !done() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let millis = i32::try_from(left.as_millis()).unwrap_or(i32::MAX).max(1);
        // SAFETY: one pollfd.
        let ready = unsafe { libc::poll(&mut poll, 1, millis) };
        if ready < 0 {
            break;
        }
        // SAFETY: as above; the reply runs here, on this thread.
        if ready > 0 && unsafe { DNSServiceProcessResult(sd_ref) } != NO_ERROR {
            break;
        }
    }
    // SAFETY: as above, and not used after.
    unsafe { DNSServiceRefDeallocate(sd_ref) };
}

extern "C" fn browsed(
    _sd_ref: ServiceRef,
    flags: Flags,
    _interface: u32,
    error: ErrorType,
    name: *const c_char,
    regtype: *const c_char,
    domain: *const c_char,
    context: *mut c_void,
) {
    if error != NO_ERROR || name.is_null() || regtype.is_null() || domain.is_null() || context.is_null() {
        return;
    }
    // SAFETY: the context `smb_hosts` gave, alive while the reply can run;
    // C strings the API gives for the call.
    let (services, service) = unsafe {
        (
            &*context.cast::<RefCell<Vec<Service>>>(),
            Service { name: CStr::from_ptr(name).to_owned(), regtype: CStr::from_ptr(regtype).to_owned(), domain: CStr::from_ptr(domain).to_owned() },
        )
    };
    let Ok(mut services) = services.try_borrow_mut() else { return };
    // The same computer comes once for each network interface.
    services.retain(|known| *known != service);
    if flags & FLAG_ADD != 0 {
        services.push(service);
    }
}

extern "C" fn resolved(
    _sd_ref: ServiceRef,
    _flags: Flags,
    _interface: u32,
    error: ErrorType,
    _fullname: *const c_char,
    host: *const c_char,
    _port: u16,
    _txt_len: u16,
    _txt: *const u8,
    context: *mut c_void,
) {
    if error != NO_ERROR || host.is_null() || context.is_null() {
        return;
    }
    // SAFETY: the context `resolve` gave, alive while the reply can run; a
    // C string the API gives.
    let (slot, host) = unsafe { (&*context.cast::<RefCell<Option<String>>>(), CStr::from_ptr(host).to_string_lossy()) };
    let host = host.trim_end_matches('.');
    let Ok(mut slot) = slot.try_borrow_mut() else { return };
    if !host.is_empty() && slot.is_none() {
        *slot = Some(host.to_string());
    }
}
