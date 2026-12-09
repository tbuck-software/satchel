//! Satchel rules and the vacation reply as a Sieve script on the IMAP server
//! (ManageSieve), so they run while the app is closed.
//!
//! The person's own server setup is never destroyed. Before anything is
//! written the active script is read back; another active script is either
//! kept running through a small `include` wrapper or replaced — both only on
//! an explicit choice. Without one the push stops at [`PushOutcome::NeedsConsent`]
//! and the rules keep running locally.
//!
//! The server script is an addition, not a replacement: every rule keeps
//! running in Satchel too, so it also fires while the app is closed. Flags
//! (`mark_read`, `star`) are idempotent. A move is too: mail the server filed
//! away from the Inbox carries the `$SatchelFiled` keyword, Satchel runs its
//! rules on it once more, and a move into the folder it is already in does
//! nothing. A forward is not idempotent: the local engine leaves a message
//! to the server when a forward of the rule to the same address, with a
//! trigger that matches the message, may have run there when it arrived (kept through failed and unfinished pushes,
//! settled by [`service::verify`]), and the server marks what it forwarded
//! (`$SatchelFwd`). The whole gate is described in [`crate::rules`].

pub mod compiler;
pub mod remote;
pub mod service;

use serde::{Deserialize, Serialize};

use crate::db::server_rules::ServerScript;
use crate::providers::managesieve::{ManageSieveClient, ScriptInfo, SieveError};
use compiler::{
    is_satchel_script, sieve_string, wrapped_script_name, wrapper_script, CompiledScript,
};

/// The script Satchel owns.
pub const OWN_SCRIPT: &str = "satchel";
/// The wrapper that runs Satchel's script and the one that was active before.
pub const WRAPPER_SCRIPT: &str = "satchel-main";

/// How many foreign scripts are read (all are listed), how much of each is
/// kept, and how long reading them may take.
const MAX_READ_SCRIPTS: usize = 20;
const MAX_SCRIPT_BYTES: usize = 16 * 1024;
const LISTING_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// What to do when another script is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationChoice {
    /// Never take over: stop and ask. Background pushes always use this.
    Ask,
    /// Activate a wrapper that includes both scripts (needs `include`).
    Wrapper,
    /// Activate Satchel's script instead; the other one stops running.
    Replace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationMode {
    /// `satchel` itself is the active script.
    Direct,
    /// `satchel-main` is active and includes `satchel` and the other script.
    Wrapper,
}

impl ActivationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Wrapper => "wrapper",
        }
    }
}

#[derive(Debug)]
pub enum PushOutcome {
    Activated {
        mode: ActivationMode,
        /// The script that was active before Satchel's, restored on disable.
        previous_active: Option<String>,
        warnings: Option<String>,
    },
    /// Another script is active and no choice was made; nothing was written.
    NeedsConsent {
        active_script: String,
        include_available: bool,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error(transparent)]
    Sieve(#[from] SieveError),
    /// A script by one of Satchel's names exists and is not Satchel's.
    #[error("a foreign script is named {0}")]
    NameTaken(String),
    /// A script was rewritten or deleted elsewhere while Satchel was at it.
    #[error("{0} changed on the server meanwhile")]
    Changed(String),
    #[error("the server lacks the include extension")]
    IncludeUnavailable,
    #[error("the server reports {found:?} active after the push")]
    Unverified { found: Option<String> },
}

impl PushError {
    pub fn message_key(&self) -> &'static str {
        match self {
            Self::Sieve(error) => error.message_key(),
            Self::NameTaken(_) => "backend.errors.serverRules.nameTaken",
            Self::Changed(_) => "backend.errors.serverRules.scriptChanged",
            Self::IncludeUnavailable => "backend.errors.serverRules.includeUnavailable",
            Self::Unverified { .. } => "backend.errors.serverRules.unverified",
        }
    }
}

fn active_name(scripts: &[ScriptInfo]) -> Option<String> {
    scripts
        .iter()
        .find(|script| script.active)
        .map(|script| script.name.clone())
}

fn exists(scripts: &[ScriptInfo], name: &str) -> bool {
    scripts.iter().any(|script| script.name == name)
}

/// `content`, found under one of Satchel's names, is Satchel's: the marker,
/// and for the wrapper exactly the includes Satchel writes.
fn is_ours(name: &str, content: &str) -> bool {
    if name == WRAPPER_SCRIPT {
        wrapped_script_name(content, OWN_SCRIPT).is_some()
    } else {
        is_satchel_script(content)
    }
}

fn includes_own(content: &str) -> bool {
    content.contains(&format!("include :personal {};", sieve_string(OWN_SCRIPT)))
}

/// An active `satchel-main` that is not (or no longer) Satchel's but still
/// runs `satchel`: neither may be touched, and Satchel's script still runs.
async fn edited_wrapper_runs_own(
    client: &mut ManageSieveClient,
    active: Option<&str>,
) -> Result<(), PushError> {
    if active == Some(WRAPPER_SCRIPT) {
        let content = client.get_script(WRAPPER_SCRIPT).await?;
        if !is_ours(WRAPPER_SCRIPT, &content) && includes_own(&content) {
            return Err(PushError::NameTaken(WRAPPER_SCRIPT.to_string()));
        }
    }
    Ok(())
}

/// Right before overwriting or deleting `name`: it must still hold what was
/// read earlier (`None`: nothing). ManageSieve cannot make either conditional.
/// Returns the content now there.
async fn recheck(
    client: &mut ManageSieveClient,
    name: &str,
    seen: Option<&str>,
) -> Result<Option<String>, PushError> {
    let present = exists(&client.list_scripts().await?, name);
    let now = if present {
        Some(client.get_script(name).await?)
    } else {
        None
    };
    match now.as_deref() {
        Some(content) if now.as_deref() != seen && !is_ours(name, content) => {
            Err(PushError::NameTaken(name.to_string()))
        }
        Some(_) if now.as_deref() != seen => Err(PushError::Changed(name.to_string())),
        _ => Ok(now),
    }
}

/// DELETESCRIPT, unless the script is gone already; a changed one stops here.
async fn delete_seen(
    client: &mut ManageSieveClient,
    name: &str,
    seen: &str,
) -> Result<(), PushError> {
    if recheck(client, name, Some(seen)).await?.is_some() {
        client.delete_script(name).await?;
    }
    Ok(())
}

/// A script named `name` exists and is Satchel's. `Err(NameTaken)` when the
/// name is taken by someone else's script.
async fn owned(
    client: &mut ManageSieveClient,
    scripts: &[ScriptInfo],
    name: &str,
) -> Result<Option<String>, PushError> {
    if !exists(scripts, name) {
        return Ok(None);
    }
    let content = client.get_script(name).await?;
    if is_ours(name, &content) {
        Ok(Some(content))
    } else {
        Err(PushError::NameTaken(name.to_string()))
    }
}

/// Owned or absent: `None` also when the name belongs to someone else.
/// Any other failure (a timeout, a dropped connection) propagates; reading
/// it as "not ours" would report a removal that never happened.
async fn owned_or_none(
    client: &mut ManageSieveClient,
    scripts: &[ScriptInfo],
    name: &str,
) -> Result<Option<String>, PushError> {
    match owned(client, scripts, name).await {
        Err(PushError::NameTaken(_)) => Ok(None),
        other => other,
    }
}

/// The scripts on the server that Satchel did not write, the active one
/// first, for display only. A script that cannot be read is listed by name.
/// The flag says whether the session is still usable afterwards.
pub async fn foreign_scripts(
    client: &mut ManageSieveClient,
) -> Result<(Vec<ServerScript>, bool), SieveError> {
    let deadline = tokio::time::Instant::now() + LISTING_BUDGET;
    let mut scripts = tokio::time::timeout_at(deadline, client.list_scripts())
        .await
        .map_err(|_| SieveError::Timeout)??;
    scripts.sort_by_key(|script| !script.active);

    let mut usable = true;
    let mut wrapped = None;
    let mut listed: Vec<ServerScript> = Vec::new();
    for script in scripts {
        let ours_by_name = script.name == OWN_SCRIPT || script.name == WRAPPER_SCRIPT;
        let mut content = None;
        if usable && (ours_by_name || listed.len() < MAX_READ_SCRIPTS) {
            match tokio::time::timeout_at(deadline, client.get_script(&script.name)).await {
                Ok(Ok(text)) => content = Some(text),
                Ok(Err(SieveError::Refused(_))) => {}
                // Timed out or out of step: no further command can be trusted.
                Ok(Err(_)) | Err(_) => usable = false,
            }
        }
        if script.active && script.name == WRAPPER_SCRIPT {
            wrapped = content
                .as_deref()
                .and_then(|content| wrapped_script_name(content, OWN_SCRIPT));
        }
        // Hidden only when read and found to be Satchel's.
        if ours_by_name
            && content
                .as_deref()
                .is_some_and(|content| is_ours(&script.name, content))
        {
            continue;
        }
        let mut truncated = false;
        if let Some(text) = content.as_mut() {
            if text.len() > MAX_SCRIPT_BYTES {
                let end = (0..=MAX_SCRIPT_BYTES)
                    .rev()
                    .find(|index| text.is_char_boundary(*index))
                    .unwrap_or(0);
                text.truncate(end);
                truncated = true;
            }
        }
        listed.push(ServerScript {
            name: script.name,
            active: script.active,
            content,
            truncated,
            after_satchel: false,
        });
    }
    for script in &mut listed {
        script.after_satchel = wrapped.as_deref() == Some(script.name.as_str());
    }
    Ok((listed, usable))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    /// `satchel` becomes (or stays) the active script.
    Direct { previous: Option<String> },
    /// `satchel-main` includes `satchel`, then `other`.
    Wrapper { other: String },
}

/// What a push will do, decided from what the server holds right now. Nothing
/// has been written yet: the caller records [`PlannedPush::mode`] and
/// [`PlannedPush::previous_active`] first, so a push that breaks off after
/// SETACTIVE still knows what to restore.
#[derive(Debug)]
pub struct PlannedPush {
    plan: Plan,
    active: Option<String>,
    /// Satchel's own `satchel` and `satchel-main` as read, if they exist.
    own_script: Option<String>,
    own_wrapper: Option<String>,
}

impl PlannedPush {
    pub fn mode(&self) -> ActivationMode {
        match self.plan {
            Plan::Direct { .. } => ActivationMode::Direct,
            Plan::Wrapper { .. } => ActivationMode::Wrapper,
        }
    }

    /// The script to re-activate when server rules are turned off.
    pub fn previous_active(&self) -> Option<String> {
        match &self.plan {
            Plan::Direct { previous } => previous.clone(),
            Plan::Wrapper { other } => Some(other.clone()),
        }
    }
}

#[derive(Debug)]
pub enum Planned {
    Ready(PlannedPush),
    /// Another script is active and no matching choice was made.
    NeedsConsent {
        active_script: String,
        include_available: bool,
    },
}

/// Read the server's scripts and decide how Satchel's script will run.
///
/// `previous_active` is what an earlier push recorded. `expected_active` is
/// the script the person saw when they chose `Wrapper` or `Replace`: if
/// another one is active by now, the question is asked again.
pub async fn plan(
    client: &mut ManageSieveClient,
    choice: ActivationChoice,
    previous_active: Option<String>,
    expected_active: Option<&str>,
) -> Result<Planned, PushError> {
    let include_available = client.capabilities().has_extension("include");
    let scripts = client.list_scripts().await?;
    let own_script = owned(client, &scripts, OWN_SCRIPT).await?;
    let active = active_name(&scripts);
    edited_wrapper_runs_own(client, active.as_deref()).await?;
    let own_wrapper = owned_or_none(client, &scripts, WRAPPER_SCRIPT).await?;
    let foreign_wrapper = exists(&scripts, WRAPPER_SCRIPT) && own_wrapper.is_none();
    let is_satchel_name = |name: &str| name == OWN_SCRIPT || name == WRAPPER_SCRIPT;

    let plan = match active.as_deref() {
        None => Plan::Direct { previous: None },
        Some(OWN_SCRIPT) => Plan::Direct {
            previous: previous_active
                .filter(|name| exists(&scripts, name) && !is_satchel_name(name)),
        },
        Some(WRAPPER_SCRIPT) if own_wrapper.is_some() => {
            let wrapped = own_wrapper
                .as_deref()
                .and_then(|content| wrapped_script_name(content, OWN_SCRIPT))
                .filter(|other| exists(&scripts, other) && !is_satchel_name(other));
            match wrapped {
                Some(other) => Plan::Wrapper { other },
                // Satchel's own wrapper around a script that is gone: it is
                // Satchel's to replace, and there is nothing left to keep.
                None => Plan::Direct { previous: None },
            }
        }
        Some(name) => {
            let consent = || Planned::NeedsConsent {
                active_script: name.to_string(),
                include_available,
            };
            if choice == ActivationChoice::Ask || expected_active != Some(name) {
                return Ok(consent());
            }
            // A foreign script named like Satchel's wrapper can neither be
            // wrapped nor replaced: turning off would mistake it for ours.
            if name == WRAPPER_SCRIPT || foreign_wrapper {
                return Err(PushError::NameTaken(WRAPPER_SCRIPT.to_string()));
            }
            match choice {
                ActivationChoice::Wrapper if !include_available => {
                    return Err(PushError::IncludeUnavailable)
                }
                ActivationChoice::Wrapper => Plan::Wrapper {
                    other: name.to_string(),
                },
                _ => Plan::Direct {
                    previous: Some(name.to_string()),
                },
            }
        }
    };
    Ok(Planned::Ready(PlannedPush {
        plan,
        active,
        own_script,
        own_wrapper,
    }))
}

#[derive(Debug)]
pub enum Applied {
    /// Verified active; the server's warnings.
    Activated { warnings: Option<String> },
    /// Another script became active while Satchel was writing. It stays.
    NeedsConsent { active_script: String },
}

/// The active script is not what was planned for: ask about someone else's,
/// fail otherwise so that the next push plans afresh.
fn changed(found: Option<String>) -> Result<Applied, PushError> {
    match found {
        Some(name) if name != OWN_SCRIPT && name != WRAPPER_SCRIPT => Ok(Applied::NeedsConsent {
            active_script: name,
        }),
        found => Err(PushError::Unverified { found }),
    }
}

/// Write `compiled` as `satchel` and activate the planned script, then read
/// the active script back.
pub async fn apply(
    client: &mut ManageSieveClient,
    planned: &PlannedPush,
    compiled: &CompiledScript,
) -> Result<Applied, PushError> {
    let seen = planned.own_script.as_deref();
    let warnings = store(client, OWN_SCRIPT, &compiled.content, seen).await?;
    let expected = match &planned.plan {
        Plan::Direct { .. } => OWN_SCRIPT,
        Plan::Wrapper { other } => {
            let wrapper = wrapper_script(OWN_SCRIPT, other);
            if planned.own_wrapper.as_deref() != Some(wrapper.as_str()) {
                let seen = planned.own_wrapper.as_deref();
                store(client, WRAPPER_SCRIPT, &wrapper, seen).await?;
            }
            WRAPPER_SCRIPT
        }
    };
    if planned.active.as_deref() != Some(expected) {
        // ManageSieve has no conditional SETACTIVE: look again right before
        // it, since webmail may have switched scripts during the upload.
        let now = active_name(&client.list_scripts().await?);
        if now.as_deref() != Some(expected) {
            if now != planned.active {
                return changed(now);
            }
            client.set_active(expected).await?;
        }
    }
    // A wrapper of ours that is no longer used (inactive now) goes away.
    if expected == OWN_SCRIPT {
        if let Some(seen) = planned.own_wrapper.as_deref() {
            delete_seen(client, WRAPPER_SCRIPT, seen).await?;
        }
    }

    // Read back: a push only counts once the server says it is active.
    let found = active_name(&client.list_scripts().await?);
    if found.as_deref() != Some(expected) {
        if found == planned.active {
            return Err(PushError::Unverified { found });
        }
        return changed(found);
    }
    Ok(Applied::Activated { warnings })
}

/// [`plan`] and [`apply`] in one go, for callers with nothing to record in
/// between.
pub async fn push(
    client: &mut ManageSieveClient,
    compiled: &CompiledScript,
    choice: ActivationChoice,
    previous_active: Option<String>,
    expected_active: Option<&str>,
) -> Result<PushOutcome, PushError> {
    match plan(client, choice, previous_active, expected_active).await? {
        Planned::NeedsConsent {
            active_script,
            include_available,
        } => Ok(PushOutcome::NeedsConsent {
            active_script,
            include_available,
        }),
        Planned::Ready(planned) => match apply(client, &planned, compiled).await? {
            Applied::Activated { warnings } => Ok(PushOutcome::Activated {
                mode: planned.mode(),
                previous_active: planned.previous_active(),
                warnings,
            }),
            Applied::NeedsConsent { active_script } => Ok(PushOutcome::NeedsConsent {
                active_script,
                include_available: client.capabilities().has_extension("include"),
            }),
        },
    }
}

/// HAVESPACE, CHECKSCRIPT where the server knows it, then PUTSCRIPT over what
/// `seen` says is there.
async fn store(
    client: &mut ManageSieveClient,
    name: &str,
    content: &str,
    seen: Option<&str>,
) -> Result<Option<String>, PushError> {
    client.have_space(name, content.len()).await?;
    if client.capabilities().version.is_some() {
        client.check_script(content).await?;
    }
    // Deleted meanwhile (turned off elsewhere): writing it anew would undo that.
    if recheck(client, name, seen).await?.is_none() && seen.is_some() {
        return Err(PushError::Changed(name.to_string()));
    }
    Ok(client.put_script(name, content).await?)
}

/// Stop running Satchel's script: re-activate what was active before (or
/// nothing), then delete Satchel's own scripts. Foreign scripts are never
/// touched, and a script by our name that is not ours stays. Safe to repeat.
pub async fn remove(
    client: &mut ManageSieveClient,
    previous_active: Option<&str>,
) -> Result<(), PushError> {
    let scripts = client.list_scripts().await?;
    let own = owned_or_none(client, &scripts, OWN_SCRIPT).await?;
    let wrapper = owned_or_none(client, &scripts, WRAPPER_SCRIPT).await?;
    let active = active_name(&scripts);
    edited_wrapper_runs_own(client, active.as_deref()).await?;
    let ours_active = match active.as_deref() {
        Some(OWN_SCRIPT) => own.is_some(),
        Some(WRAPPER_SCRIPT) => wrapper.is_some(),
        _ => false,
    };
    if ours_active {
        // As before activating: a script chosen meanwhile stays active.
        let scripts = client.list_scripts().await?;
        if active_name(&scripts) == active {
            // The wrapper says what it runs now; another device may have
            // changed that since this one recorded it.
            let before = if active.as_deref() == Some(WRAPPER_SCRIPT) {
                let content = client.get_script(WRAPPER_SCRIPT).await?;
                let Some(name) = wrapped_script_name(&content, OWN_SCRIPT) else {
                    return Err(PushError::NameTaken(WRAPPER_SCRIPT.to_string()));
                };
                Some(name)
            } else {
                previous_active.map(str::to_string)
            };
            let restore = before.filter(|name| {
                exists(&scripts, name) && name != OWN_SCRIPT && name != WRAPPER_SCRIPT
            });
            client
                .set_active(restore.as_deref().unwrap_or_default())
                .await?;
        }
    }
    if let Some(seen) = wrapper.as_deref() {
        delete_seen(client, WRAPPER_SCRIPT, seen).await?;
    }
    if let Some(seen) = own.as_deref() {
        delete_seen(client, OWN_SCRIPT, seen).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "push_cases.rs"]
mod tests;
