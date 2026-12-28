//! logind session/power actions (`SPEC-SHELL-001` FR-SHELL-013).
//!
//! Log Out resolves the current session from `XDG_SESSION_ID` or
//! `GetSessionByPID` and calls `TerminateSession`; Restart/Shut Down/Suspend
//! call `Reboot(false)`/`PowerOff(false)`/`Suspend(false)` on the system bus.
//! Failures are returned as diagnostic strings so the shell remains usable.

use futures::channel::mpsc::UnboundedSender;

pub const LOGIND_SERVICE: &str = "org.freedesktop.login1";
pub const LOGIND_PATH: &str = "/org/freedesktop/login1";
pub const LOGIND_INTERFACE: &str = "org.freedesktop.login1.Manager";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionAction {
    Logout,
    Restart,
    Shutdown,
    Suspend,
}

impl SessionAction {
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Logout => "logout",
            Self::Restart => "restart",
            Self::Shutdown => "shutdown",
            Self::Suspend => "suspend",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionActionResult {
    pub action: SessionAction,
    pub result: Result<(), String>,
}

async fn resolve_session_id(
    connection: &zbus::Connection,
    env_session_id: Option<&str>,
) -> Result<String, String> {
    if let Some(id) = env_session_id.map(str::trim).filter(|id| !id.is_empty()) {
        return Ok(id.to_owned());
    }
    let reply = connection
        .call_method(
            Some(LOGIND_SERVICE),
            LOGIND_PATH,
            Some(LOGIND_INTERFACE),
            "GetSessionByPID",
            &(std::process::id(),),
        )
        .await
        .map_err(|error| format!("could not resolve the current session: {error}"))?;
    let path = reply
        .body()
        .deserialize::<zbus::zvariant::OwnedObjectPath>()
        .map_err(|error| format!("invalid logind session path reply: {error}"))?;
    let path_text = path.as_str();
    path_text
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("logind returned an invalid session path: {path_text}"))
}

async fn call_logind_unit(
    connection: &zbus::Connection,
    method: &str,
    body: &(bool,),
) -> Result<(), String> {
    let reply = connection
        .call_method(
            Some(LOGIND_SERVICE),
            LOGIND_PATH,
            Some(LOGIND_INTERFACE),
            method,
            body,
        )
        .await
        .map_err(|error| error.to_string())?;
    reply
        .body()
        .deserialize::<()>()
        .map_err(|error| error.to_string())
}

/// Performs a session/power action on an existing (system or mock) bus
/// connection.
pub async fn perform_action_on(
    connection: &zbus::Connection,
    action: SessionAction,
    env_session_id: Option<&str>,
) -> Result<(), String> {
    match action {
        SessionAction::Logout => {
            let session_id = resolve_session_id(connection, env_session_id).await?;
            let reply = connection
                .call_method(
                    Some(LOGIND_SERVICE),
                    LOGIND_PATH,
                    Some(LOGIND_INTERFACE),
                    "TerminateSession",
                    &(session_id.as_str(),),
                )
                .await
                .map_err(|error| error.to_string())?;
            reply
                .body()
                .deserialize::<()>()
                .map_err(|error| error.to_string())
        }
        SessionAction::Restart => call_logind_unit(connection, "Reboot", &(false,)).await,
        SessionAction::Shutdown => call_logind_unit(connection, "PowerOff", &(false,)).await,
        SessionAction::Suspend => call_logind_unit(connection, "Suspend", &(false,)).await,
    }
}

/// Connects to the system bus and performs `action`.
pub async fn perform_action(
    action: SessionAction,
    env_session_id: Option<&str>,
) -> Result<(), String> {
    let connection = zbus::Connection::system()
        .await
        .map_err(|error| format!("system bus unavailable: {error}"))?;
    perform_action_on(&connection, action, env_session_id).await
}

/// Spawns a worker thread for one action and reports its result on `results`.
pub fn spawn_action(
    action: SessionAction,
    env_session_id: Option<String>,
    results: UnboundedSender<SessionActionResult>,
) {
    let _ = std::thread::Builder::new()
        .name("foxycat-shell-logind".to_owned())
        .spawn(move || {
            let result = zbus::block_on(perform_action(action, env_session_id.as_deref()));
            let _ = results.unbounded_send(SessionActionResult { action, result });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REQ: FR-SHELL-013 — action labels cover the four session/power actions.
    #[test]
    fn action_labels() {
        assert_eq!(SessionAction::Logout.label_key(), "logout");
        assert_eq!(SessionAction::Restart.label_key(), "restart");
        assert_eq!(SessionAction::Shutdown.label_key(), "shutdown");
        assert_eq!(SessionAction::Suspend.label_key(), "suspend");
    }
}
