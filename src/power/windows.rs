use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Power::{
    PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired, PowerSetRequest,
};
use windows::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};

/// Holds the display and the system awake until dropped.
pub struct Awake(Option<HANDLE>);

impl Awake {
    pub fn hold() -> Self {
        let reason = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(w!("Showing live video").0.cast_mut()) },
        };
        // SAFETY: the reason's text is a constant, which the call only reads, and the handle is a
        // live one until it is closed in `drop`.
        let request = unsafe {
            PowerCreateRequest(&reason).and_then(|request| {
                PowerSetRequest(request, PowerRequestDisplayRequired)
                    .and_then(|()| PowerSetRequest(request, PowerRequestSystemRequired))
                    .inspect_err(|_| drop(CloseHandle(request)))?;
                Ok(request)
            })
        };
        if let Err(e) = &request {
            log::warn!("the display may sleep during play: {e}");
        }
        Self(request.ok())
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(request) = self.0.take() {
            // SAFETY: the handle came from `PowerCreateRequest` and is closed once. Closing it
            // ends what was asked for.
            let _ = unsafe { CloseHandle(request) };
        }
    }
}
