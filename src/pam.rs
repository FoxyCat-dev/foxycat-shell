//! PAM lock-screen authentication (`SPEC-SHELL-001` FR-SHELL-012).
//!
//! Uses the system `libpam` through a small FFI boundary with the dedicated
//! `foxycat-lock` PAM service. The conversation callback runs on the PAM
//! worker thread, forwards secret/visible/info/error prompts to the lock UI,
//! blocks for the UI reply, and never logs or persists responses. Passwords
//! stay in masked UI input and are redacted from `Debug` output.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::mpsc::Receiver;

use foxycat_ui::iced::futures::channel::mpsc::UnboundedSender;

pub const PAM_SERVICE: &str = "foxycat-lock";

const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;
const MAX_RESPONSE_LEN: usize = 4096;

#[repr(C)]
struct PamHandle {
    _private: [u8; 0],
}

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

#[repr(C)]
struct PamConv {
    conv: Option<
        unsafe extern "C" fn(
            c_int,
            *mut *const PamMessage,
            *mut *mut PamResponse,
            *mut c_void,
        ) -> c_int,
    >,
    appdata_ptr: *mut c_void,
}

unsafe extern "C" {
    fn pam_start(
        service_name: *const c_char,
        user: *const c_char,
        pam_conversation: *const PamConv,
        pamh: *mut *mut PamHandle,
    ) -> c_int;
    fn pam_authenticate(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_end(pamh: *mut PamHandle, pam_status: c_int) -> c_int;
    fn pam_strerror(pamh: *mut PamHandle, errnum: c_int) -> *const c_char;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PamPrompt {
    Secret(String),
    Visible(String),
    Info(String),
    Error(String),
}

impl PamPrompt {
    pub fn requires_input(&self) -> bool {
        matches!(self, Self::Secret(_) | Self::Visible(_))
    }

    pub fn is_secret(&self) -> bool {
        matches!(self, Self::Secret(_))
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Secret(message)
            | Self::Visible(message)
            | Self::Info(message)
            | Self::Error(message) => message,
        }
    }
}

/// Reply sent from the UI back to a blocked PAM conversation. `Input` carries
/// a secret and its `Debug` implementation is redacted.
pub enum PamReply {
    Input(String),
    Continue,
}

impl std::fmt::Debug for PamReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input(_) => f.write_str("PamReply::Input(***)"),
            Self::Continue => f.write_str("PamReply::Continue"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PamOutcome {
    Success,
    Failed(String),
    Error(String),
}

pub type PamPromptEvent = (u64, PamPrompt);
pub type PamResultEvent = (u64, PamOutcome);

struct ConversationContext {
    generation: u64,
    prompts: UnboundedSender<PamPromptEvent>,
    replies: Receiver<PamReply>,
}

unsafe fn free_responses(responses: *mut PamResponse, count: usize) {
    unsafe {
        if responses.is_null() {
            return;
        }
        for index in 0..count {
            let response = &mut *responses.add(index);
            if !response.resp.is_null() {
                libc::free(response.resp as *mut c_void);
                response.resp = std::ptr::null_mut();
            }
        }
        libc::free(responses as *mut c_void);
    }
}

unsafe extern "C" fn conversation(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    unsafe {
        if num_msg <= 0 || msg.is_null() || resp.is_null() || appdata_ptr.is_null() {
            return PAM_CONV_ERR;
        }
        let context = &*(appdata_ptr as *const ConversationContext);
        let count = num_msg as usize;
        // SAFETY: calloc zero-initializes the response array; PAM frees it on success.
        let responses = libc::calloc(count, std::mem::size_of::<PamResponse>()) as *mut PamResponse;
        if responses.is_null() {
            return PAM_BUF_ERR;
        }

        for index in 0..count {
            // SAFETY: PAM provides an array of `num_msg` message pointers.
            let message_ptr = *msg.add(index);
            if message_ptr.is_null() {
                free_responses(responses, count);
                *resp = std::ptr::null_mut();
                return PAM_CONV_ERR;
            }
            let message = &*message_ptr;
            let text = if message.msg.is_null() {
                String::new()
            } else {
                CStr::from_ptr(message.msg).to_string_lossy().into_owned()
            };
            let prompt = match message.msg_style {
                PAM_PROMPT_ECHO_OFF => PamPrompt::Secret(text),
                PAM_PROMPT_ECHO_ON => PamPrompt::Visible(text),
                PAM_TEXT_INFO => PamPrompt::Info(text),
                PAM_ERROR_MSG => PamPrompt::Error(text),
                _ => {
                    free_responses(responses, count);
                    *resp = std::ptr::null_mut();
                    return PAM_CONV_ERR;
                }
            };
            let needs_input = prompt.requires_input();
            if context
                .prompts
                .unbounded_send((context.generation, prompt))
                .is_err()
            {
                free_responses(responses, count);
                *resp = std::ptr::null_mut();
                return PAM_CONV_ERR;
            }
            let reply = match context.replies.recv() {
                Ok(reply) => reply,
                Err(_) => {
                    free_responses(responses, count);
                    *resp = std::ptr::null_mut();
                    return PAM_CONV_ERR;
                }
            };
            let response_pointer = match (needs_input, reply) {
                (true, PamReply::Input(value)) => {
                    if value.len() > MAX_RESPONSE_LEN {
                        free_responses(responses, count);
                        *resp = std::ptr::null_mut();
                        return PAM_CONV_ERR;
                    }
                    match CString::new(value) {
                        Ok(cstring) => cstring.into_raw(),
                        Err(_) => {
                            free_responses(responses, count);
                            *resp = std::ptr::null_mut();
                            return PAM_CONV_ERR;
                        }
                    }
                }
                (false, PamReply::Continue) => std::ptr::null_mut(),
                _ => {
                    free_responses(responses, count);
                    *resp = std::ptr::null_mut();
                    return PAM_CONV_ERR;
                }
            };
            (*responses.add(index)).resp = response_pointer;
            (*responses.add(index)).resp_retcode = 0;
        }
        *resp = responses;
        PAM_SUCCESS
    }
}

fn pam_error_text(handle: *mut PamHandle, status: c_int) -> String {
    // SAFETY: pam_strerror accepts a valid handle or null and returns a static string.
    let pointer = unsafe { pam_strerror(handle, status) };
    if pointer.is_null() {
        format!("PAM error {status}")
    } else {
        // SAFETY: pam_strerror returns a NUL-terminated string.
        unsafe { CStr::from_ptr(pointer) }
            .to_string_lossy()
            .into_owned()
    }
}

fn authenticate_with_pam(
    service: &str,
    username: &str,
    generation: u64,
    prompts: &UnboundedSender<PamPromptEvent>,
    replies: Receiver<PamReply>,
) -> PamOutcome {
    let service = match CString::new(service) {
        Ok(value) => value,
        Err(_) => return PamOutcome::Error("invalid PAM service name".to_owned()),
    };
    let username_c = match CString::new(username) {
        Ok(value) => value,
        Err(_) => return PamOutcome::Error("invalid username for PAM".to_owned()),
    };
    let context = Box::new(ConversationContext {
        generation,
        prompts: prompts.clone(),
        replies,
    });
    let conversation = PamConv {
        conv: Some(conversation),
        appdata_ptr: &*context as *const ConversationContext as *mut c_void,
    };
    let mut handle: *mut PamHandle = std::ptr::null_mut();
    // SAFETY: service, username_c, conversation and handle are valid pointers.
    let start_status = unsafe {
        pam_start(
            service.as_ptr(),
            username_c.as_ptr(),
            &conversation,
            &mut handle,
        )
    };
    if start_status != PAM_SUCCESS || handle.is_null() {
        let message = pam_error_text(handle, start_status);
        if !handle.is_null() {
            // SAFETY: handle was created by pam_start.
            unsafe {
                pam_end(handle, start_status);
            }
        }
        return PamOutcome::Error(message);
    }
    // SAFETY: handle is an initialized PAM transaction.
    let auth_status = unsafe { pam_authenticate(handle, 0) };
    let message = if auth_status == PAM_SUCCESS {
        None
    } else {
        Some(pam_error_text(handle, auth_status))
    };
    // SAFETY: ends the initialized PAM transaction; responses were freed by libpam.
    unsafe {
        pam_end(handle, auth_status);
    }
    if auth_status == PAM_SUCCESS {
        PamOutcome::Success
    } else if auth_status == 7 {
        PamOutcome::Failed(message.unwrap_or_else(|| "authentication failed".to_owned()))
    } else {
        PamOutcome::Error(message.unwrap_or_else(|| format!("PAM error {auth_status}")))
    }
}

/// Spawns a PAM authentication attempt for the current user using the
/// `foxycat-lock` service. Prompts are forwarded to `prompts`; responses come
/// from `replies`; the final outcome is sent on `results`.
pub fn spawn_pam_auth(
    generation: u64,
    username: String,
    prompts: UnboundedSender<PamPromptEvent>,
    replies: Receiver<PamReply>,
    results: UnboundedSender<PamResultEvent>,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("foxycat-shell-pam".to_owned())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                authenticate_with_pam(PAM_SERVICE, &username, generation, &prompts, replies)
            }))
            .unwrap_or_else(|_| PamOutcome::Error("PAM authentication worker panicked".to_owned()));
            let _ = results.unbounded_send((generation, outcome));
        })
        .map(|_| ())
        .map_err(|error| format!("failed to spawn PAM worker: {error}"))
}

/// Backoff delay after the Nth consecutive failed attempt: 1s, 2s, 4s, 5s,
/// then capped at 5s.
pub fn backoff_seconds(consecutive_failures: u32) -> u64 {
    if consecutive_failures == 0 {
        return 0;
    }
    let shift = consecutive_failures.saturating_sub(1).min(3);
    1u64.checked_shl(shift).unwrap_or(5).min(5)
}

/// Extracts a human display name from a GECOS field, falling back to the
/// username.
pub fn display_name_from_gecos(gecos: &str, username: &str) -> String {
    let trimmed = gecos.split(',').next().unwrap_or("").trim();
    if trimmed.is_empty() {
        username.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Returns `(username, display_name)` for the current effective user.
pub fn current_user() -> (String, String) {
    // SAFETY: getpwuid_r writes into the provided passwd and buffer.
    unsafe {
        let uid = libc::geteuid();
        let mut buffer_len = libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX);
        if buffer_len < 1024 {
            buffer_len = 16384;
        }
        let mut buffer = vec![0u8; buffer_len as usize];
        let mut passwd: libc::passwd = std::mem::zeroed();
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let status = libc::getpwuid_r(
            uid,
            &mut passwd,
            buffer.as_mut_ptr() as *mut c_char,
            buffer.len(),
            &mut result,
        );
        if status == 0 && !result.is_null() && !passwd.pw_name.is_null() {
            let username = CStr::from_ptr(passwd.pw_name)
                .to_string_lossy()
                .into_owned();
            let gecos = if passwd.pw_gecos.is_null() {
                String::new()
            } else {
                CStr::from_ptr(passwd.pw_gecos)
                    .to_string_lossy()
                    .into_owned()
            };
            let display_name = display_name_from_gecos(&gecos, &username);
            return (username, display_name);
        }
    }
    let username = std::env::var("USER")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "user".to_owned());
    (username.clone(), username)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::channel::mpsc::{TryRecvError, unbounded};
    use std::sync::mpsc::channel;

    fn test_message(style: c_int, text: &CString) -> PamMessage {
        PamMessage {
            msg_style: style,
            msg: text.as_ptr(),
        }
    }

    /// REQ: FR-SHELL-012 — backoff delays are 1s, 2s, 4s, capped at 5s, and
    /// zero when no failures have occurred.
    #[test]
    fn backoff_progression() {
        assert_eq!(backoff_seconds(0), 0);
        assert_eq!(backoff_seconds(1), 1);
        assert_eq!(backoff_seconds(2), 2);
        assert_eq!(backoff_seconds(3), 4);
        assert_eq!(backoff_seconds(4), 5);
        assert_eq!(backoff_seconds(5), 5);
        assert_eq!(backoff_seconds(50), 5);
    }

    /// REQ: FR-SHELL-012 — GECOS display names extract the first field and
    /// fall back to the username.
    #[test]
    fn display_name_extraction() {
        assert_eq!(
            display_name_from_gecos("Alice Smith,Room 1,,,", "alice"),
            "Alice Smith"
        );
        assert_eq!(display_name_from_gecos("   ,,", "alice"), "alice");
        assert_eq!(display_name_from_gecos("", "bob"), "bob");
        let (user, display) = current_user();
        assert!(!user.is_empty());
        assert!(!display.is_empty());
    }

    /// REQ: FR-SHELL-012 — PAM conversation forwards secret/info prompts,
    /// allocates response strings for input prompts, and rejects mismatched
    /// replies or cancelled channels without leaking response arrays.
    #[test]
    fn pam_conversation_forwards_prompts_and_builds_responses() {
        let (prompt_tx, mut prompt_rx) = unbounded();
        let (reply_tx, reply_rx) = channel();
        let context = Box::new(ConversationContext {
            generation: 7,
            prompts: prompt_tx,
            replies: reply_rx,
        });
        let password_prompt = CString::new("Password:").unwrap();
        let info_prompt = CString::new("Second factor").unwrap();
        let messages = [
            test_message(PAM_PROMPT_ECHO_OFF, &password_prompt),
            test_message(PAM_TEXT_INFO, &info_prompt),
        ];
        let mut pointers: Vec<*const PamMessage> = messages.iter().map(|m| m as *const _).collect();
        reply_tx.send(PamReply::Input("s3cret".to_owned())).unwrap();
        reply_tx.send(PamReply::Continue).unwrap();
        let mut responses: *mut PamResponse = std::ptr::null_mut();
        let status = unsafe {
            conversation(
                messages.len() as c_int,
                pointers.as_mut_ptr(),
                &mut responses,
                &*context as *const ConversationContext as *mut c_void,
            )
        };
        assert_eq!(status, PAM_SUCCESS);
        assert!(!responses.is_null());
        match prompt_rx.try_recv() {
            Ok((generation, PamPrompt::Secret(prompt))) => {
                assert_eq!(generation, 7);
                assert_eq!(prompt, "Password:");
            }
            other => panic!("expected secret prompt, got {other:?}"),
        }
        match prompt_rx.try_recv() {
            Ok((generation, PamPrompt::Info(prompt))) => {
                assert_eq!(generation, 7);
                assert_eq!(prompt, "Second factor");
            }
            other => panic!("expected info prompt, got {other:?}"),
        }
        assert!(matches!(prompt_rx.try_recv(), Err(TryRecvError::Empty)));
        unsafe {
            let first = &*responses.add(0);
            assert_eq!(CStr::from_ptr(first.resp).to_str().unwrap(), "s3cret");
            let second = &*responses.add(1);
            assert!(second.resp.is_null());
            free_responses(responses, 2);
        }

        // Mismatched response (Continue for a secret prompt) fails cleanly.
        let (prompt_tx, _prompt_rx) = unbounded();
        let (reply_tx, reply_rx) = channel();
        let context = Box::new(ConversationContext {
            generation: 8,
            prompts: prompt_tx,
            replies: reply_rx,
        });
        reply_tx.send(PamReply::Continue).unwrap();
        let mut pointers = [&messages[0] as *const PamMessage];
        let mut responses: *mut PamResponse = std::ptr::null_mut();
        let status = unsafe {
            conversation(
                1,
                pointers.as_mut_ptr(),
                &mut responses,
                &*context as *const ConversationContext as *mut c_void,
            )
        };
        assert_eq!(status, PAM_CONV_ERR);
        assert!(responses.is_null());

        // Dropping the reply sender cancels the conversation.
        let (prompt_tx, _prompt_rx) = unbounded();
        let (reply_tx, reply_rx) = channel();
        drop(reply_tx);
        let context = Box::new(ConversationContext {
            generation: 9,
            prompts: prompt_tx,
            replies: reply_rx,
        });
        let mut pointers = [&messages[0] as *const PamMessage];
        let mut responses: *mut PamResponse = std::ptr::null_mut();
        let status = unsafe {
            conversation(
                1,
                pointers.as_mut_ptr(),
                &mut responses,
                &*context as *const ConversationContext as *mut c_void,
            )
        };
        assert_eq!(status, PAM_CONV_ERR);
        assert!(responses.is_null());
    }
}
