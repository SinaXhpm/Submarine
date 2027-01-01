// Docker management commands. Each runs through a fresh exec channel on
// the live SSH session, so the user's PTY is untouched. All actions are
// non-destructive — no remove / rm / down here per product directive.
// The cross-platform story: every command uses the standard `docker` CLI,
// which behaves identically on Linux / macOS / Windows hosts. The two
// places we diverge are (a) `docker compose` (modern plugin) vs the old
// `docker-compose` script, and (b) the in-container shell for an exec
// terminal — both handled inline below.

use crate::ssh_manager::SshState;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tauri::Emitter;
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex as TokioMutex;
use tokio::task::AbortHandle;

const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024; // 4 MB cap for logs

// State for active streaming sessions (live logs, etc.) keyed by a
// frontend-generated stream id so the user can stop them individually, with
// the session each one reads from.
#[derive(Default)]
pub struct DockerStreams {
    pub streams: Arc<TokioMutex<HashMap<String, (String, AbortHandle)>>>,
}
impl DockerStreams {
    pub fn new() -> Self { Self::default() }

    /// Ends the session's streams: a stream holds its own channel, which
    /// kept the connection up after a Disconnect, with `docker logs -f`
    /// running on the server and its lines still coming in.
    pub async fn stop_for_session(&self, session_id: &str) {
        self.streams.lock().await.retain(|_, (sid, h)| {
            let mine = sid == session_id;
            if mine { h.abort(); }
            !mine
        });
    }

    /// Ends every stream: the profile closes.
    pub async fn stop_all(&self) {
        for (_, (_, h)) in self.streams.lock().await.drain() {
            h.abort();
        }
    }
}

// ---- helpers ----------------------------------------------------------------

// POSIX-safe quoting: wrap in single quotes, escape internal single quotes.
// Works on the typical Linux/macOS docker host. Windows servers running
// docker almost always use WSL2 (POSIX), so this is the right default.
// `pub(crate)` — lib.rs's `open_terminal` reuses it to quote a shell path
// for the "use my default shell" setting rather than duplicate the escaping.
pub(crate) fn shq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

// Validate a docker object name (container/image/volume/network/project).
// Docker's accepted character set is roughly [a-zA-Z0-9_.-], plus colon
// and slash for image:tag and repo paths. Reject anything else so we never
// hand a shell-metachar-laced string to the remote shell.
fn is_safe_name(s: &str) -> bool {
    if s.is_empty() || s.len() > 512 {
        return false;
    }
    // A leading '-' would be read as a flag even though the value is quoted:
    // `docker inspect '-f{{...}}'` is still a flag to docker, not a name.
    // No real container/image/volume/network name starts with one.
    if s.starts_with('-') {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':' | '/'))
}

// A compose file path can include spaces and unusual characters; we
// validate only against shell-injection risk (no $`;|&<>(){}newline).
fn is_safe_path(s: &str) -> bool {
    if s.is_empty() || s.len() > 4096 {
        return false;
    }
    // A leading '-' would be read as a flag where the path is a bare argument
    // (e.g. `head … <path>`). A real path can always be written `./-name`.
    if s.starts_with('-') {
        return false;
    }
    !s.chars().any(|c| matches!(c,
        '\0' | '\n' | '\r' | ';' | '|' | '&' | '`' | '$' |
        '<' | '>' | '(' | ')' | '{' | '}' | '*' | '?' | '!' | '\\'
    ))
}

async fn run_capture(
    state: &SshState,
    session_id: &str,
    cmd: &str,
    timeout_secs: u64,
) -> Result<(i32, String), String> {
    let session_arc = {
        let connections = state.connections.lock().await;
        connections
            .get(session_id)
            .map(Arc::clone)
            .ok_or_else(|| "Session not connected".to_string())?
    };
    let channel = crate::shell_sftp::open_session_channel(&session_arc).await?;
    // sh reads it, whatever the login shell is (remote_sh). Sending it and
    // reading what it prints share the time limit.
    let wrapped = format!("{}\necho __DOCK_EXIT:$?", cmd);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    crate::remote_sh::run_script(&channel, &wrapped, deadline).await?;
    let mut stream = channel.into_stream();
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let read_fut = async {
        let mut tmp = [0u8; 8192];
        loop {
            match stream.read(&mut tmp).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() + n > MAX_OUTPUT_BYTES {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
            }
        }
    };
    tokio::time::timeout_at(deadline, read_fut)
        .await
        .map_err(|_| format!("docker command timed out after {}s", timeout_secs))?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (code, out) = if let Some(idx) = text.rfind("__DOCK_EXIT:") {
        let after = &text[idx + "__DOCK_EXIT:".len()..];
        let code: i32 = after
            .trim()
            .split_whitespace()
            .next()
            .unwrap_or("1")
            .parse()
            .unwrap_or(1);
        (code, text[..idx].trim_end_matches('\n').to_string())
    } else {
        (1, text.trim_end_matches('\n').to_string())
    };
    Ok((code, out))
}

// Run a docker command, sudo-retry if the daemon-socket permission failed.
// Returns (success, output, used_sudo). Output is stdout+stderr merged.
async fn run_docker_smart(
    state: &SshState,
    session_id: &str,
    docker_cmd: &str,
    timeout: u64,
) -> Result<(bool, String, bool), String> {
    let plain = format!("{} 2>&1", docker_cmd);
    let with_sudo = format!("sudo -n {} 2>&1", docker_cmd);
    run_with_sudo_retry(state, session_id, &plain, &with_sudo, timeout).await
}

// A compose command (`args` after `compose`), sudo-retried like the others.
async fn run_compose_smart(
    state: &SshState,
    session_id: &str,
    args: &str,
    timeout: u64,
) -> Result<(bool, String, bool), String> {
    let plain = format!("{} 2>&1", compose_command(args, false));
    let with_sudo = format!("{} 2>&1", compose_command(args, true));
    run_with_sudo_retry(state, session_id, &plain, &with_sudo, timeout).await
}

// Runs `plain`; when that failed on the daemon socket's permission, runs
// `with_sudo` instead. Both are whole commands: the caller decides where
// `sudo -n` goes (in front of a compose command, not of the shell code that
// picks it).
async fn run_with_sudo_retry(
    state: &SshState,
    session_id: &str,
    plain: &str,
    with_sudo: &str,
    timeout: u64,
) -> Result<(bool, String, bool), String> {
    let (code1, out1) = run_capture(state, session_id, plain, timeout).await?;
    let lower = out1.to_lowercase();
    let needs_sudo = code1 != 0
        && (lower.contains("permission denied")
            || lower.contains("cannot connect to the docker daemon")
            || lower.contains("dial unix /var/run/docker.sock")
            || lower.contains("/var/run/docker.sock: connect: permission"));
    if code1 == 0 || !needs_sudo {
        return Ok((code1 == 0, out1, false));
    }
    let (code2, out2) = run_capture(state, session_id, with_sudo, timeout).await?;
    // A sudo that can't run says less than Docker's own answer.
    if sudo_refused(code2, &out2) {
        return Ok((false, out1, false));
    }
    Ok((code2 == 0, out2, true))
}

/// The `sudo -n` retry ended in sudo itself: no sudo (Alpine, OpenWrt), a
/// password it may not ask for, or a login it turns away.
fn sudo_refused(code: i32, out: &str) -> bool {
    let m = out.to_ascii_lowercase();
    code != 0
        && (crate::sudo_missing(code, out)
            || m.trim_start().starts_with("sudo:")
            || m.contains("not in the sudoers")
            || m.contains("may not run sudo")
            || m.contains("is not allowed to execute"))
}

#[derive(Serialize)]
pub struct DockerActionResult {
    pub success: bool,
    pub output: String,
    pub used_sudo: bool,
}

#[derive(Serialize)]
pub struct DockerTextResult {
    pub success: bool,
    pub data: String,
    pub used_sudo: bool,
}

// ---- container actions -----------------------------------------------------

#[tauri::command]
pub async fn ssh_docker_container_action(
    state: tauri::State<'_, SshState>,
    session_id: String,
    container: String,
    action: String,
) -> Result<DockerActionResult, String> {
    if !is_safe_name(&container) {
        return Err("invalid container name".into());
    }
    // Allow-list: no remove / rm — explicit product directive.
    let valid = matches!(
        action.as_str(),
        "start" | "stop" | "restart" | "pause" | "unpause" | "kill"
    );
    if !valid {
        return Err(format!("invalid action: {}", action));
    }
    let cmd = format!("docker {} {}", action, shq(&container));
    let (success, output, used_sudo) = run_docker_smart(&state, &session_id, &cmd, 60).await?;
    Ok(DockerActionResult {
        success,
        output,
        used_sudo,
    })
}

// ---- inspect / stats / logs (one-shot) -------------------------------------

#[tauri::command]
pub async fn ssh_docker_inspect(
    state: tauri::State<'_, SshState>,
    session_id: String,
    kind: String,
    name: String,
) -> Result<DockerTextResult, String> {
    if !is_safe_name(&name) {
        return Err("invalid name".into());
    }
    let prefix = match kind.as_str() {
        "container" => "container",
        "image" => "image",
        "volume" => "volume",
        "network" => "network",
        _ => return Err("invalid inspect kind".into()),
    };
    let cmd = format!("docker {} inspect {}", prefix, shq(&name));
    let (success, data, used_sudo) = run_docker_smart(&state, &session_id, &cmd, 20).await?;
    Ok(DockerTextResult {
        success,
        data,
        used_sudo,
    })
}

#[tauri::command]
pub async fn ssh_docker_stats(
    state: tauri::State<'_, SshState>,
    session_id: String,
    // Optional container filter. When Some, we ask docker for just that
    // one container's stats — an ~80 ms probe on a quiet daemon and a
    // few hundred bytes on the wire. When None, keep the full-list
    // behaviour so callers that render a resource panel across all
    // containers still work unchanged.
    container: Option<String>,
) -> Result<DockerTextResult, String> {
    // Lean field list (only what the Stats panel renders). Kept as a plain const
    // so the doubled `{{ }}` are literal docker-template braces, not format! args.
    const STATS_FMT: &str = "docker stats --no-stream --format '{{.Name}}|{{.CPUPerc}}|{{.MemUsage}}|{{.MemPerc}}|{{.NetIO}}|{{.BlockIO}}|{{.PIDs}}'";
    let cmd = match container.as_deref() {
        Some(name) => {
            if !is_safe_name(name) {
                return Err("invalid container name".into());
            }
            format!("{} {}", STATS_FMT, shq(name))
        }
        None => STATS_FMT.to_string(),
    };
    let (success, data, used_sudo) = run_docker_smart(&state, &session_id, &cmd, 20).await?;
    Ok(DockerTextResult {
        success,
        data,
        used_sudo,
    })
}

#[tauri::command]
pub async fn ssh_docker_logs(
    state: tauri::State<'_, SshState>,
    session_id: String,
    container: String,
    tail: u32,
) -> Result<DockerTextResult, String> {
    if !is_safe_name(&container) {
        return Err("invalid container name".into());
    }
    let cap_tail = tail.min(50_000);
    let cmd = format!(
        "docker logs --tail {} --timestamps {}",
        cap_tail,
        shq(&container)
    );
    let (success, data, used_sudo) = run_docker_smart(&state, &session_id, &cmd, 30).await?;
    Ok(DockerTextResult {
        success,
        data,
        used_sudo,
    })
}

// ---- networks --------------------------------------------------------------

#[tauri::command]
pub async fn ssh_docker_networks(
    state: tauri::State<'_, SshState>,
    session_id: String,
) -> Result<DockerTextResult, String> {
    let cmd = "docker network ls --format '{{.ID}}|{{.Name}}|{{.Driver}}|{{.Scope}}'";
    let (success, data, used_sudo) = run_docker_smart(&state, &session_id, cmd, 15).await?;
    Ok(DockerTextResult {
        success,
        data,
        used_sudo,
    })
}

// ---- lightweight per-resource list commands --------------------------------
// Separate from the umbrella `ssh_info_probe_section "docker"` so the Docker
// tab can ask for just what the active sub-tab needs — no `docker stats`,
// `docker system df`, or `docker images` round-trips on first paint when the
// user only wanted the container list. Each one runs a single docker call so
// the round-trip stays in the ~100–300 ms range on a quiet daemon.

#[tauri::command]
pub async fn ssh_docker_containers(
    state: tauri::State<'_, SshState>,
    session_id: String,
) -> Result<DockerTextResult, String> {
    // Lean field list (only what the UI renders) instead of `{{json .}}` — skips
    // the unused, often-bulky .Labels/.Mounts/.Networks/.Command per container.
    let cmd = "docker ps -a --format '{{.ID}}|{{.Image}}|{{.Names}}|{{.Status}}|{{.State}}|{{.Ports}}'";
    let (success, data, used_sudo) = run_docker_smart(&state, &session_id, cmd, 15).await?;
    Ok(DockerTextResult { success, data, used_sudo })
}

#[tauri::command]
pub async fn ssh_docker_images_list(
    state: tauri::State<'_, SshState>,
    session_id: String,
) -> Result<DockerTextResult, String> {
    let cmd = "docker images --format '{{.Repository}}|{{.Tag}}|{{.ID}}|{{.Size}}|{{.CreatedSince}}'";
    let (success, data, used_sudo) = run_docker_smart(&state, &session_id, cmd, 15).await?;
    Ok(DockerTextResult { success, data, used_sudo })
}

#[tauri::command]
pub async fn ssh_docker_volumes_list(
    state: tauri::State<'_, SshState>,
    session_id: String,
) -> Result<DockerTextResult, String> {
    let cmd = "docker volume ls --format '{{.Name}}|{{.Driver}}|{{.Mountpoint}}'";
    let (success, data, used_sudo) = run_docker_smart(&state, &session_id, cmd, 15).await?;
    Ok(DockerTextResult { success, data, used_sudo })
}

// ---- compose ---------------------------------------------------------------

// Compose plugin first (`docker compose`); fall back to legacy script if
// the plugin isn't installed. Caller never has to care which is present.
/// A compose command with `args`: the compose plugin (`docker compose`) when
/// the server has it, else the old `docker-compose`. The choice is made in
/// the same shell as the command. (It used to be made inside `( … )`, a
/// subshell, so it was lost: with the plugin, "compose ls" ran a bare
/// `ls --all` and the `-f` actions failed. And `sudo -n` in front of the
/// whole line was a syntax error.) With `sudo`, `sudo -n` goes in front of
/// the compose command itself. `$CCMD` is unquoted on purpose: `docker
/// compose` is two words.
fn compose_command(args: &str, sudo: bool) -> String {
    format!(
        "if docker compose version >/dev/null 2>&1; then CCMD='docker compose'; else CCMD='docker-compose'; fi; {}$CCMD {}",
        if sudo { "sudo -n " } else { "" },
        args
    )
}

#[tauri::command]
pub async fn ssh_docker_compose_list(
    state: tauri::State<'_, SshState>,
    session_id: String,
) -> Result<DockerTextResult, String> {
    // Plain tabular output (NAME / STATUS / CONFIG FILES) — `--format json`
    // turned out to be flaky across docker versions: some emit a JSON array,
    // others JSONL, others prefix deprecation warnings to the JSON which
    // breaks `JSON.parse`. The text columns are stable since the compose
    // plugin was added and are trivially parseable on the frontend.
    let (success, data, used_sudo) = run_compose_smart(&state, &session_id, "ls --all", 20).await?;
    Ok(DockerTextResult {
        success,
        data,
        used_sudo,
    })
}

// Per-container compose info. Reads docker's own labels — every container
// started by compose carries `com.docker.compose.project`, `…service`, and
// `…project.config_files`. Output is pipe-separated, one container per line:
//   <name>|<project>|<config_files>|<service>|<state>
// Containers without compose labels still appear (project + service empty)
// so the frontend can filter them out without a second round-trip.
#[tauri::command]
pub async fn ssh_docker_compose_per_container(
    state: tauri::State<'_, SshState>,
    session_id: String,
) -> Result<DockerTextResult, String> {
    // Note the unusual quoting: the docker format string itself contains
    // double quotes (Go template's `{{.Label "key"}}`), so we wrap the
    // whole thing in single quotes for the shell. r#"…"# lets us embed
    // those literal double quotes without backslash escaping.
    let cmd = r#"docker ps -a --no-trunc --format '{{.Names}}|{{.Label "com.docker.compose.project"}}|{{.Label "com.docker.compose.project.config_files"}}|{{.Label "com.docker.compose.service"}}|{{.State}}'"#;
    let (success, data, used_sudo) = run_docker_smart(&state, &session_id, cmd, 15).await?;
    Ok(DockerTextResult {
        success,
        data,
        used_sudo,
    })
}

#[tauri::command]
pub async fn ssh_docker_compose_services(
    state: tauri::State<'_, SshState>,
    session_id: String,
    compose_file: String,
) -> Result<DockerTextResult, String> {
    if !is_safe_path(&compose_file) {
        return Err("invalid compose file path".into());
    }
    let args = format!("-f {} ps --all --format json", shq(&compose_file));
    let (success, data, used_sudo) = run_compose_smart(&state, &session_id, &args, 30).await?;
    Ok(DockerTextResult {
        success,
        data,
        used_sudo,
    })
}

#[tauri::command]
pub async fn ssh_docker_compose_action(
    state: tauri::State<'_, SshState>,
    session_id: String,
    compose_file: String,
    action: String,
    service: Option<String>,
) -> Result<DockerActionResult, String> {
    if !is_safe_path(&compose_file) {
        return Err("invalid compose file path".into());
    }
    // No `down` — product directive: no delete-like operations.
    let valid = matches!(action.as_str(), "up" | "restart" | "pull" | "start" | "stop");
    if !valid {
        return Err(format!("invalid compose action: {}", action));
    }
    let svc = if let Some(s) = service.as_deref() {
        if !is_safe_name(s) {
            return Err("invalid service name".into());
        }
        format!(" {}", shq(s))
    } else {
        String::new()
    };
    // `up` runs detached; without `-d` it'd hang the channel waiting on
    // the foreground process group.
    let action_args = match action.as_str() {
        "up" => "up -d --no-deps".to_string(),
        other => other.to_string(),
    };
    let args = format!("-f {} {}{}", shq(&compose_file), action_args, svc);
    let (success, output, used_sudo) = run_compose_smart(&state, &session_id, &args, 300).await?;
    Ok(DockerActionResult {
        success,
        output,
        used_sudo,
    })
}

#[tauri::command]
pub async fn ssh_docker_compose_view(
    state: tauri::State<'_, SshState>,
    session_id: String,
    compose_file: String,
) -> Result<DockerTextResult, String> {
    if !is_safe_path(&compose_file) {
        return Err("invalid compose file path".into());
    }
    // Plain cat, no docker — works even if the file's project is stopped.
    // Hard-cap via head so a misconfigured path can't dump a binary at us.
    let cmd = format!("head -c 524288 {} 2>&1", shq(&compose_file));
    let (code, data) = run_capture(&state, &session_id, &cmd, 10).await?;
    Ok(DockerTextResult {
        success: code == 0,
        data,
        used_sudo: false,
    })
}

// ---- prune (safe defaults only) --------------------------------------------

// We expose ONLY the conservative variants — `prune` without `-a` or
// `--volumes`. That removes stopped containers, dangling images, unused
// networks, and the build cache. Named volumes, tagged images, and
// running containers are never touched. Anything more aggressive would
// risk silent data loss and is excluded by product directive.
#[tauri::command]
pub async fn ssh_docker_prune(
    state: tauri::State<'_, SshState>,
    session_id: String,
    scope: String,
) -> Result<DockerActionResult, String> {
    let cmd = match scope.as_str() {
        "containers" => "docker container prune -f".to_string(),
        "images" => "docker image prune -f".to_string(), // dangling only — no -a
        "networks" => "docker network prune -f".to_string(),
        "builder" => "docker builder prune -f".to_string(),
        "system" => "docker system prune -f".to_string(), // safe defaults
        _ => return Err("invalid prune scope".into()),
    };
    let (success, output, used_sudo) = run_docker_smart(&state, &session_id, &cmd, 120).await?;
    Ok(DockerActionResult {
        success,
        output,
        used_sudo,
    })
}

// ---- live logs streaming ---------------------------------------------------

#[tauri::command]
pub async fn ssh_docker_logs_start(
    app: tauri::AppHandle,
    state: tauri::State<'_, SshState>,
    streams: tauri::State<'_, DockerStreams>,
    session_id: String,
    stream_id: String,
    container: String,
    tail: u32,
) -> Result<(), String> {
    if !is_safe_name(&container) {
        return Err("invalid container name".into());
    }
    let cap_tail = tail.min(50_000);

    let session_arc = {
        let connections = state.connections.lock().await;
        connections
            .get(&session_id)
            .map(Arc::clone)
            .ok_or_else(|| "Session not connected".to_string())?
    };
    let channel = crate::shell_sftp::open_session_channel(&session_arc).await?;
    // -f for follow; we own the channel for the lifetime of the stream.
    // sudo fallback: we try plain first, but follow can't easily re-try
    // sudo mid-stream, so we pre-detect by running a quick probe.
    let probe_cmd = format!("docker inspect --type=container {} >/dev/null 2>&1; echo $?", shq(&container));
    let (_, probe_out) = run_capture(&state, &session_id, &probe_cmd, 10)
        .await
        .unwrap_or((1, "1".into()));
    let use_sudo = probe_out.trim() != "0";

    let raw_cmd = format!(
        "docker logs -f --tail {} --timestamps {} 2>&1",
        cap_tail,
        shq(&container)
    );
    let cmd = if use_sudo {
        format!("sudo -n {}", raw_cmd)
    } else {
        raw_cmd
    };
    // The logs then come for as long as they are wanted; only starting has a
    // time limit.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    crate::remote_sh::run_script(&channel, &cmd, deadline).await?;
    let mut stream = channel.into_stream();

    let app_clone = app.clone();
    let stream_id_clone = stream_id.clone();
    let event_name = format!("docker-logs-{}", stream_id_clone);
    let close_event = format!("docker-logs-closed-{}", stream_id_clone);
    let streams_map = streams.streams.clone();

    // Held until the entry is in: a stream that ends at once takes its entry
    // out at its end, and would do so before there is one, which then stays.
    let mut running = streams.streams.lock().await;
    // tokio::spawn (not tauri::async_runtime::spawn) so we get a native
    // JoinHandle and its `.abort_handle()` — we want to be able to stop
    // the stream from another command later via DockerStreams.
    let handle = tokio::spawn(async move {
        // Coalesce log output: a chatty container's `docker logs -f` can emit a
        // firehose, and one event per 8 KB read flooded the frontend (each event
        // triggered a setLogs + full re-render of the growing <pre>). Accumulate
        // and flush at most every ~30 ms, or sooner past a size cap.
        // `stream.read` is cancel-safe, so racing it against the flush timer in
        // select! never drops data.
        const FLUSH_CAP: usize = 256 * 1024;
        const FLUSH_WINDOW: std::time::Duration = std::time::Duration::from_millis(30);
        let mut buf = [0u8; 8192];
        let mut out: Vec<u8> = Vec::new();
        // The flush timer is armed when bytes come and parked far ahead after a
        // flush (as the terminal pump's, ssh_manager.rs), so a quiet container
        // wakes this task zero times instead of ~33 times a second. A flush may
        // keep the start of a character in `out` (below); the next bytes arm
        // the timer again, so it can't wait there.
        let park = || tokio::time::Instant::now() + std::time::Duration::from_secs(24 * 3600);
        let flush_timer = tokio::time::sleep_until(park());
        tokio::pin!(flush_timer);
        let mut armed = false;
        let flush_logs = |out: &mut Vec<u8>, final_flush: bool| {
            let text = take_text(out, final_flush);
            if !text.is_empty() {
                let _ = app_clone.emit(&event_name, text);
            }
        };
        loop {
            tokio::select! {
                r = stream.read(&mut buf) => {
                    match r {
                        Ok(0) => { flush_logs(&mut out, true); break; }
                        Ok(n) => {
                            out.extend_from_slice(&buf[..n]);
                            if out.len() >= FLUSH_CAP {
                                flush_logs(&mut out, false);
                            } else if !armed {
                                flush_timer.as_mut().reset(tokio::time::Instant::now() + FLUSH_WINDOW);
                                armed = true;
                            }
                        }
                        Err(_) => { flush_logs(&mut out, true); break; }
                    }
                }
                _ = &mut flush_timer => {
                    flush_logs(&mut out, false);
                    flush_timer.as_mut().reset(park());
                    armed = false;
                }
            }
        }
        let _ = app_clone.emit(&close_event, serde_json::json!({}));
        // Drop our own entry on natural close so the map doesn't grow.
        let mut map = streams_map.lock().await;
        map.remove(&stream_id_clone);
    });

    running.insert(stream_id, (session_id, handle.abort_handle()));
    Ok(())
}

/// Takes what can be shown now out of `out`. The start of a character that isn't
/// all here yet stays in it for the next read to finish, unless this is the
/// `last` of the stream. Bytes that are no text at all (a container that logs
/// Latin-1, or binary) show as the replacement character and never hold back
/// what follows them.
fn take_text(out: &mut Vec<u8>, last: bool) -> String {
    let end = out.len() - if last { 0 } else { unfinished_char(out) };
    let text = String::from_utf8_lossy(&out[..end]).into_owned();
    out.drain(..end);
    text
}

/// How many bytes at the end of `b` are the start of a UTF-8 character whose
/// rest isn't there: 0 to 3.
fn unfinished_char(b: &[u8]) -> usize {
    for (k, &c) in b.iter().rev().take(3).enumerate() {
        let len = match c {
            0x80..=0xBF => continue,
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        return if len > k + 1 { k + 1 } else { 0 };
    }
    0
}

#[cfg(test)]
mod log_text_tests {
    use super::take_text;

    #[test]
    fn a_character_cut_in_two_waits_for_its_rest() {
        let mut out = "a€".as_bytes()[..3].to_vec();
        assert_eq!(take_text(&mut out, false), "a");
        out.push(0xAC);
        assert_eq!(take_text(&mut out, false), "€");
        assert!(out.is_empty());
        out.extend(&"😀".as_bytes()[..3]);
        assert_eq!(take_text(&mut out, false), "");
        // The stream ends there: it shows as what it is.
        assert_eq!(take_text(&mut out, true), "\u{FFFD}");
        assert!(out.is_empty());
    }

    // One bad byte a flush went out, and the rest waited: a container logging
    // Latin-1 fell further behind with each line.
    #[test]
    fn bytes_that_are_no_text_hold_nothing_back() {
        let mut out = b"caf\xe9 1\ncaf\xe9 2\n\xff\xfe\x80\x80\x80\x80\nend\n".to_vec();
        let text = take_text(&mut out, false);
        assert!(text.starts_with("caf\u{FFFD} 1\ncaf\u{FFFD} 2\n") && text.ends_with("\nend\n"), "{text:?}");
        assert!(out.is_empty());
    }
}

#[tauri::command]
pub async fn ssh_docker_logs_stop(
    streams: tauri::State<'_, DockerStreams>,
    stream_id: String,
) -> Result<(), String> {
    if let Some((_, h)) = streams.streams.lock().await.remove(&stream_id) {
        h.abort();
    }
    Ok(())
}

// ---- terminal exec into container ------------------------------------------

/// The command line for a terminal in `container`. Shell auto-detect runs
/// inside the container: prefer bash, fall back to sh, fall back to ash
/// (Alpine). Anything more exotic and the user can jump in via a regular ssh
/// terminal and figure it out.
///
/// The login shell runs this line as it is (one of the few, see remote_sh):
/// the terminal is its stdin, so no script can come there first. So it is a
/// plain command with quoted words only, the same in sh, csh and fish: no
/// line break, no `!`, no redirection outside the quotes.
fn container_terminal_command(container: &str, use_sudo: bool) -> String {
    let inner = r#"if command -v bash >/dev/null 2>&1; then exec bash; elif command -v sh >/dev/null 2>&1; then exec sh; elif command -v ash >/dev/null 2>&1; then exec ash; else echo 'no shell found in container' && exit 1; fi"#;
    let docker_cmd = format!("docker exec -it {} sh -c {}", shq(container), shq(inner));
    if use_sudo {
        format!("sudo -n {}", docker_cmd)
    } else {
        docker_cmd
    }
}

// Opens a PTY-backed exec channel running `docker exec -it <name> <shell>`
// with shell auto-detect: try bash → sh. Wires into the same terminal-IO
// pipeline (`terminal-output-<id>` events + write/resize/close commands)
// the regular shell terminal uses, so xterm.js on the frontend works
// without any branch — just a different exec target.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn open_container_terminal(
    app: tauri::AppHandle,
    state: tauri::State<'_, SshState>,
    session_id: String,
    terminal_id: String,
    container: String,
    cols: u32,
    rows: u32,
    use_sudo: bool,
    session_log: Option<crate::session_log::Request>,
) -> Result<(), String> {
    use crate::ssh_manager::TerminalCommand;

    if !is_safe_name(&container) {
        return Err("invalid container name".into());
    }
    let session_arc = {
        let connections = state.connections.lock().await;
        connections
            .get(&session_id)
            .map(Arc::clone)
            .ok_or_else(|| "Session not connected".to_string())?
    };
    let channel = crate::shell_sftp::open_session_channel(&session_arc).await?;
    channel
        .request_pty(false, "xterm-256color", cols, rows, 0, 0, &[])
        .await
        .map_err(|e| e.to_string())?;

    let terminal_cmd = container_terminal_command(&container, use_sudo);
    channel
        .exec(true, terminal_cmd.as_bytes())
        .await
        .map_err(|e| e.to_string())?;

    let (tx, rx) = tokio::sync::mpsc::channel::<TerminalCommand>(32);
    let (resize_tx, resize_rx) = tokio::sync::watch::channel(crate::ssh_manager::PtySize {
        cols,
        rows,
    });
    state
        .terminal_txs
        .lock()
        .await
        .insert(terminal_id.clone(), tx);
    state
        .resize_txs
        .lock()
        .await
        .insert(terminal_id.clone(), resize_tx);

    // Same pump as the SSH terminal (see open_terminal): coalesced output
    // (~8ms / size cap, base64 batches) and a split read/write channel whose
    // read side is always drained — required by russh's channel backpressure.
    let log = crate::start_session_log(&app, &terminal_id, session_log);
    tauri::async_runtime::spawn(crate::ssh_manager::run_pty_pump(
        app.clone(),
        terminal_id.clone(),
        channel,
        log,
        rx,
        resize_rx,
    ));

    Ok(())
}

#[cfg(test)]
mod stream_tests {
    use super::DockerStreams;

    // A tab's Disconnect ends its own log streams and no other tab's; the
    // profile closing ends them all.
    #[tokio::test]
    async fn streams_end_with_their_session() {
        let streams = DockerStreams::new();
        let forever = || tokio::spawn(async { std::future::pending::<()>().await });
        let (a, b, c) = (forever(), forever(), forever());
        {
            let mut map = streams.streams.lock().await;
            map.insert("s-a".into(), ("session-1".into(), a.abort_handle()));
            map.insert("s-b".into(), ("session-10".into(), b.abort_handle()));
            map.insert("s-c".into(), ("session-1".into(), c.abort_handle()));
        }
        streams.stop_for_session("session-1").await;
        assert!(a.await.unwrap_err().is_cancelled());
        assert!(c.await.unwrap_err().is_cancelled());
        assert_eq!(streams.streams.lock().await.keys().cloned().collect::<Vec<String>>(), vec!["s-b".to_string()]);
        streams.stop_all().await;
        assert!(b.await.unwrap_err().is_cancelled());
        assert!(streams.streams.lock().await.is_empty());
    }
}

#[cfg(test)]
mod sudo_retry_tests {
    use super::sudo_refused;

    #[test]
    fn a_sudo_that_cannot_run_leaves_dockers_own_answer() {
        assert!(sudo_refused(1, "sudo: a password is required"));
        assert!(sudo_refused(127, "sh: sudo: not found"));
        assert!(sudo_refused(1, "someone is not in the sudoers file.  This incident will be reported."));
        assert!(!sudo_refused(1, "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?"));
        assert!(!sudo_refused(0, "sudo: unable to resolve host x\nCONTAINER ID"));
    }
}

#[cfg(test)]
mod compose_command_tests {
    use super::compose_command;

    #[test]
    fn the_choice_is_made_in_the_same_shell_and_sudo_goes_on_the_compose_command() {
        let plain = compose_command("ls --all", false);
        assert!(!plain.contains('('), "no subshell: {plain}");
        assert!(plain.starts_with("if docker compose version >/dev/null 2>&1; then CCMD='docker compose'; else CCMD='docker-compose'; fi; "));
        assert!(plain.ends_with("; $CCMD ls --all"), "{plain}");
        let sudo = compose_command("-f '/srv/app/compose.yml' up -d --no-deps", true);
        assert!(sudo.ends_with("; sudo -n $CCMD -f '/srv/app/compose.yml' up -d --no-deps"), "{sudo}");
        assert_eq!(sudo.matches("sudo").count(), 1, "sudo only on the compose command: {sudo}");
    }

    // The command text in a real sh, with a stand-in `docker` (and `sudo`) on
    // PATH: with the compose plugin, without it, and through sudo.
    #[cfg(unix)]
    #[test]
    fn the_command_runs_the_right_compose_in_sh() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("sub-compose-{}", std::process::id()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let tool = |name: &str, body: &str| {
            let p = bin.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let run = |cmd: &str| {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{cmd} 2>&1"))
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .current_dir(&dir)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        // A docker with the compose plugin: `docker compose version` works.
        tool("docker", "echo \"docker $*\"");
        tool("docker-compose", "echo \"docker-compose $*\"");
        tool("sudo", "shift; \"$@\"");
        assert_eq!(run(&compose_command("ls --all", false)), "docker compose ls --all");
        assert_eq!(run(&compose_command("ls --all", true)), "docker compose ls --all");
        // Without the plugin: `docker compose` fails, the old binary runs.
        tool("docker", "[ \"$1\" = compose ] && exit 1; echo \"docker $*\"");
        assert_eq!(run(&compose_command("-f 'a b.yml' ps", false)), "docker-compose -f a b.yml ps");
        assert_eq!(run(&compose_command("-f 'a b.yml' ps", true)), "docker-compose -f a b.yml ps");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod name_tests {
    use super::{container_terminal_command, is_safe_name, is_safe_path};

    #[test]
    fn the_container_terminal_line_reads_the_same_in_any_login_shell() {
        for sudo in [false, true] {
            let line = container_terminal_command("web-1", sudo);
            assert!(!line.contains(['\n', '!', '\\', '$']), "{line}");
            // Outside quotes, only words; inside double quotes, only the `'`
            // that shq puts there.
            let (mut outside, mut quote) = (String::new(), None);
            let mut doubled = String::new();
            for c in line.chars() {
                match (quote, c) {
                    (None, '\'' | '"') => quote = Some(c),
                    (None, _) => outside.push(c),
                    (Some(q), _) if c == q => quote = None,
                    (Some('"'), _) => doubled.push(c),
                    _ => {}
                }
            }
            assert!(quote.is_none(), "{line}");
            assert!(outside.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-'), "{outside}");
            assert!(doubled.chars().all(|c| c == '\''), "{doubled}");
        }
    }

    #[test]
    fn name_rejects_leading_dash_flags() {
        // Even shell-quoted, `docker inspect '-foo'` passes `-foo` as one argv
        // token, which docker reads as a flag. A real object name never starts
        // with '-'.
        for bad in ["-f", "--privileged", "-H", "-", "-v/etc:/host"] {
            assert!(!is_safe_name(bad), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn name_accepts_real_object_names() {
        for ok in ["nginx", "my_app-1", "ghcr.io/org/app:1.2", "redis:7", "web@sha256", "proj_default"] {
            assert!(is_safe_name(ok), "{ok:?} must be accepted");
        }
    }

    #[test]
    fn name_rejects_empty_oversize_and_metachars() {
        assert!(!is_safe_name(""));
        assert!(!is_safe_name(&"a".repeat(513)));
        assert!(is_safe_name(&"a".repeat(512)));
        for bad in ["a;b", "a b", "a|b", "a$(id)", "a`b`"] {
            assert!(!is_safe_name(bad), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn path_rejects_leading_dash_flags() {
        // A compose path is a bare argument to `head`; a leading '-' would be a
        // flag. Legit paths can be written `./-name`.
        for bad in ["-rf", "--help", "-", "-c1"] {
            assert!(!is_safe_path(bad), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn path_accepts_real_paths() {
        for ok in ["/srv/app/docker-compose.yml", "./compose.yaml", "~/stack/compose.yml",
                   "/home/op/my project/compose.yml"] {
            assert!(is_safe_path(ok), "{ok:?} must be accepted");
        }
    }

    #[test]
    fn path_still_rejects_shell_metachars() {
        for bad in ["a;b", "a|b", "a`b`", "a$(id)", "a>b", "a\\b"] {
            assert!(!is_safe_path(bad), "{bad:?} must be rejected");
        }
    }
}
