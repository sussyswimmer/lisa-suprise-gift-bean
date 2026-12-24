#[cfg(target_os = "macos")]
mod macos_spaces;

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, Size, State, WebviewUrl, WebviewWindowBuilder, Wry,
};

#[derive(Serialize, Deserialize, Clone)]
struct ClaudeEvent {
    source: String,
    session: Option<String>,
    status: String,
    timestamp: String,
    preview: Option<String>,
    reason: Option<String>,
    /// The chat's name, when the helper can read one.
    #[serde(default)]
    title: Option<String>,
}

#[derive(Default)]
struct ObserverState {
    child: Mutex<Option<Child>>,
    generation: AtomicU64,
    // Generation of the running supervisor, or 0 when Bean is not observing.
    active_generation: AtomicU64,
    last_event: Mutex<Option<ClaudeEvent>>,
}

/// Menu bar items whose text follows Bean's state.
struct TrayItems {
    pause: MenuItem<Wry>,
    visibility: MenuItem<Wry>,
}

#[derive(Default)]
struct BeanState {
    observer: Arc<ObserverState>,
    asset_pack_path: Mutex<Option<String>>,
    hook_install: Mutex<()>,
}

fn publish_observer_event(app: &AppHandle, event: &ClaudeEvent) {
    // Keep the normal Tauri event for consumers that use the module API.
    let _ = app.emit("bean-claude-event", event);

    // WebKit can finish restoring the React application after the first native
    // event was emitted. Dispatch a DOM event as a second, direct delivery path
    // so the visible companion always catches the current observer state.
    let Ok(event_json) = serde_json::to_string(event) else {
        return;
    };
    let Ok(event_literal) = serde_json::to_string(&event_json) else {
        return;
    };
    let script = format!(
        "window.dispatchEvent(new CustomEvent('bean-observer-status', {{ detail: JSON.parse({event_literal}) }}));"
    );
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.eval(script);
    }
}

#[tauri::command]
fn start_observer(state: State<'_, BeanState>, app: AppHandle) -> Result<String, String> {
    let helper = resolve_sidecar_path(&app)?;
    start_supervised_observer(&state.observer, helper, move |event| {
        publish_observer_event(&app, &event)
    })
}

fn spawn_observer_helper(helper: &Path) -> Result<(Child, ChildStdout), String> {
    let mut child = Command::new(helper)
        .arg("--mode")
        .arg("observe")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to launch observer helper at {helper:?}: {e}"))?;
    match child.stdout.take() {
        Some(stdout) => Ok((child, stdout)),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            Err("observer helper did not provide stdout".into())
        }
    }
}

fn start_supervised_observer<F>(
    observer: &Arc<ObserverState>,
    helper: PathBuf,
    publish: F,
) -> Result<String, String>
where
    F: Fn(ClaudeEvent) + Send + 'static,
{
    let mut running = observer
        .child
        .lock()
        .map_err(|e| format!("observer lock failed: {e}"))?;
    if observer.active_generation.load(Ordering::SeqCst) != 0 {
        return Ok("already_running".into());
    }

    // Launch the first helper here so a missing or broken helper is reported
    // to the caller instead of only being retried in the background.
    let (child, stdout) = spawn_observer_helper(&helper)?;
    let generation = observer.generation.fetch_add(1, Ordering::SeqCst) + 1;
    observer
        .active_generation
        .store(generation, Ordering::SeqCst);
    if let Ok(mut cached) = observer.last_event.lock() {
        *cached = None;
    }
    *running = Some(child);

    let supervised = observer.clone();
    thread::spawn(move || {
        supervise_observer(&supervised, &helper, generation, stdout, publish);
        let _ = supervised.active_generation.compare_exchange(
            generation,
            0,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    });
    Ok("started".into())
}

// Keep the helper alive for as long as Bean is observing. Without this, one
// helper crash or exit silently stopped every Claude update until Bean was
// restarted or the connection was refreshed by hand.
fn supervise_observer<F>(
    observer: &ObserverState,
    helper: &Path,
    generation: u64,
    stdout: ChildStdout,
    publish: F,
) where
    F: Fn(ClaudeEvent),
{
    let is_current = || observer.generation.load(Ordering::SeqCst) == generation;
    let mut stdout = Some(stdout);
    let mut failures: u32 = 0;
    loop {
        if let Some(output) = stdout.take() {
            let started = Instant::now();
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                let Ok(event) = serde_json::from_str::<ClaudeEvent>(&line) else {
                    continue;
                };
                if !is_current() {
                    return;
                }
                if let Ok(mut last_event) = observer.last_event.lock() {
                    *last_event = Some(event.clone());
                }
                publish(event);
            }
            if started.elapsed() >= Duration::from_secs(30) {
                failures = 0;
            }
        }

        {
            let Ok(mut running) = observer.child.lock() else {
                return;
            };
            if !is_current() {
                return;
            }
            if let Some(mut child) = running.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        failures = failures.saturating_add(1);
        thread::sleep(Duration::from_millis(500 * u64::from(failures.min(10))));

        let Ok(mut running) = observer.child.lock() else {
            return;
        };
        if !is_current() {
            return;
        }
        if let Ok((child, output)) = spawn_observer_helper(helper) {
            stdout = Some(output);
            *running = Some(child);
        }
    }
}

fn stop_supervised_observer(observer: &ObserverState) -> Result<(), String> {
    let mut running = observer
        .child
        .lock()
        .map_err(|e| format!("observer lock failed: {e}"))?;
    observer.generation.fetch_add(1, Ordering::SeqCst);
    observer.active_generation.store(0, Ordering::SeqCst);
    if let Some(mut child) = running.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Ok(mut cached) = observer.last_event.lock() {
        *cached = None;
    }
    Ok(())
}

#[tauri::command]
fn get_observer_status(state: State<'_, BeanState>) -> Option<ClaudeEvent> {
    state
        .observer
        .last_event
        .lock()
        .ok()
        .and_then(|event| event.clone())
}

#[tauri::command]
fn stop_observer(state: State<'_, BeanState>) -> Result<String, String> {
    stop_supervised_observer(&state.observer)?;
    Ok("stopped".into())
}

#[tauri::command]
async fn set_asset_pack_path(
    path: String,
    state: State<'_, BeanState>,
) -> Result<serde_json::Value, String> {
    let mut lock = state
        .asset_pack_path
        .lock()
        .map_err(|e| format!("asset path lock failed: {e}"))?;
    if !Path::new(&path).exists() {
        return Err("path does not exist".into());
    }
    *lock = Some(path.clone());
    Ok(serde_json::json!({ "manifestPath": path, "path": path }))
}

#[tauri::command]
async fn request_accessibility_permission(app: AppHandle) -> Result<bool, String> {
    let sidecar = resolve_sidecar_path(&app)?;
    let output = Command::new(sidecar)
        .arg("--request-permission")
        .output()
        .map_err(|e| format!("failed to request Accessibility permission: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "Accessibility helper exited with {}",
            output.status
        ));
    }

    let event: ClaudeEvent = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("Accessibility helper returned an invalid response: {e}"))?;
    Ok(event.status != "unavailable")
}

// Test builds are ad-hoc signed, so every new build has a different signature.
// macOS keeps showing the old Accessibility switch as on while denying the new
// build. Clearing Bean's entry lets the next request register this build.
#[tauri::command]
async fn reset_accessibility_permission(app: AppHandle) -> Result<bool, String> {
    let identifier = app.config().identifier.clone();
    let status = Command::new("/usr/bin/tccutil")
        .args(["reset", "Accessibility", &identifier])
        .status()
        .map_err(|e| format!("could not reset Accessibility permission: {e}"))?;
    if !status.success() {
        return Err(format!(
            "tccutil could not reset Bean's permission ({status})"
        ));
    }
    request_accessibility_permission(app).await
}

// Claude Code learned the Interrupt hook in this version. Older versions greet
// every terminal session with a warning about a hook name they do not know.
const INTERRUPT_HOOK_SINCE: (u32, u32, u32) = (2, 1, 335);

fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split_whitespace().next()?.splitn(3, '.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch: String = parts
        .next()?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some((major, minor, patch.parse().ok()?))
}

/// Asks one Claude Code command for its version, giving up after a few seconds.
fn claude_code_version(claude: &Path) -> Option<(u32, u32, u32)> {
    // Apps opened from Finder get a bare PATH, while an npm install of Claude
    // Code needs the `node` that sits beside it.
    let path = std::env::join_paths(
        claude.parent().into_iter().map(PathBuf::from).chain(
            std::env::var_os("PATH")
                .iter()
                .flat_map(std::env::split_paths),
        ),
    )
    .ok()?;
    let mut child = Command::new(claude)
        .arg("--version")
        .env("PATH", path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().ok()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().ok()?;
    parse_version(&String::from_utf8_lossy(&output.stdout))
}

/// Whether every Claude Code installed here knows the Interrupt hook. Without
/// it, a turn ended with Esc is only noticed when its session times out.
fn supports_interrupt_hook(commands: &[PathBuf]) -> bool {
    let installed: Vec<_> = commands.iter().filter(|path| path.exists()).collect();
    !installed.is_empty()
        && installed.iter().all(|claude| {
            claude_code_version(claude).is_some_and(|version| version >= INTERRUPT_HOOK_SINCE)
        })
}

fn claude_code_commands(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".local/bin/claude"),
        home.join(".claude/local/claude"),
        PathBuf::from("/opt/homebrew/bin/claude"),
        PathBuf::from("/usr/local/bin/claude"),
    ]
}

/// The script Claude Code runs for each event. It does nothing unless Bean is
/// watching: nobody reads the queue while she is paused or closed, and it can
/// hold prompt text.
fn hook_script(sidecar: &Path, include_content: bool) -> String {
    let sidecar = sidecar.to_string_lossy().replace('\'', "'\\''");
    let content = if include_content { "content" } else { "status" };
    format!(
        "#!/bin/sh\nset -eu\n/usr/bin/pgrep -f 'bean-claude-observer --mode observe' >/dev/null 2>&1 || exit 0\nexec '{sidecar}' --claude-code-hook \"$1\" {content}\n"
    )
}

// Asking Claude Code for its version takes a moment; stay off the main thread.
#[tauri::command]
async fn install_claude_code_hooks(
    app: AppHandle,
    state: State<'_, BeanState>,
    include_content: bool,
) -> Result<String, String> {
    let _guard = state
        .hook_install
        .lock()
        .map_err(|e| format!("hook install lock failed: {e}"))?;
    let sidecar = resolve_sidecar_path(&app)?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("home directory is unavailable")?);
    let interrupts = supports_interrupt_hook(&claude_code_commands(&home));
    write_claude_code_hooks(&home, &sidecar, include_content, interrupts)?;
    Ok("Claude Code hooks installed".into())
}

fn write_claude_code_hooks(
    home: &Path,
    sidecar: &Path,
    include_content: bool,
    interrupts: bool,
) -> Result<(), String> {
    let claude_dir = home.join(".claude");
    fs::create_dir_all(&claude_dir)
        .map_err(|e| format!("could not create Claude Code settings directory: {e}"))?;

    let hook_path = claude_dir.join("bean-claude-code-hook.sh");
    // People keep settings.json in a dotfiles repository and link to it. Write
    // to the real file; replacing the link would quietly detach it.
    let settings_path = claude_dir.join("settings.json");
    let settings_path = fs::canonicalize(&settings_path).unwrap_or(settings_path);
    let mut settings = if settings_path.exists() {
        let raw = fs::read_to_string(&settings_path)
            .map_err(|e| format!("could not read Claude Code settings: {e}"))?;
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str::<Value>(&raw).map_err(|e| {
                format!("Claude Code settings are not valid JSON; Bean left them unchanged: {e}")
            })?
        }
    } else {
        json!({})
    };

    let previous = settings.clone();
    update_claude_hooks(&mut settings, interrupts)?;
    atomic_write(&hook_path, hook_script(sidecar, include_content).as_bytes())?;
    // This runs every time Bean starts; leave the file alone when it is right.
    if settings != previous {
        let pretty = serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("could not serialize Claude Code settings: {e}"))?;
        atomic_write(&settings_path, format!("{pretty}\n").as_bytes())?;
    }
    Ok(())
}

/// Takes Bean's own commands out of one hook event, leaving everyone else's.
fn remove_bean_commands(groups: &mut Vec<Value>) {
    for group in groups.iter_mut() {
        if let Some(commands) = group.get_mut("hooks").and_then(Value::as_array_mut) {
            commands.retain(|hook| {
                !hook
                    .get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|command| {
                        command.starts_with("\"$HOME/.claude/bean-claude-code-hook.sh\" ")
                    })
            });
        }
    }
    groups.retain(|group| {
        !group
            .get("hooks")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    });
}

fn update_claude_hooks(settings: &mut Value, interrupts: bool) -> Result<(), String> {
    let root = settings
        .as_object_mut()
        .ok_or("Claude Code settings must be a JSON object")?;
    let hooks = root.entry("hooks").or_insert_with(|| json!({}));
    let hooks = hooks
        .as_object_mut()
        .ok_or("Claude Code hooks must be a JSON object")?;
    let hook_command =
        |status: &str| format!("\"$HOME/.claude/bean-claude-code-hook.sh\" {status}");

    let mut events = vec![
        ("UserPromptSubmit", "working"),
        // Tool results keep a long turn alive in the helper and end a
        // permission prompt once it is answered; they are not shown directly.
        ("PostToolUse", "heartbeat"),
        ("Stop", "completed"),
        ("MessageDisplay", "reply"),
        ("StopFailure", "failed"),
        ("Notification", "attention_needed"),
        ("SessionEnd", "stopped"),
    ];
    if interrupts {
        // Esc ends a turn without a Stop hook.
        events.push(("Interrupt", "idle"));
    } else if let Some(groups) = hooks.get_mut("Interrupt").and_then(Value::as_array_mut) {
        remove_bean_commands(groups);
        if groups.is_empty() {
            hooks.remove("Interrupt");
        }
    }
    for (event, status) in events {
        let groups = hooks.entry(event.to_string()).or_insert_with(|| json!([]));
        let groups = groups
            .as_array_mut()
            .ok_or_else(|| format!("Claude Code hook '{event}' must be an array"))?;
        remove_bean_commands(groups);
        groups.push(json!({
            "matcher": "",
            "hooks": [{ "type": "command", "command": hook_command(status) }]
        }));
    }

    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let temp = path.with_extension(format!("bean-{}.tmp", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(if path.extension().is_some_and(|ext| ext == "sh") {
                0o700
            } else {
                // Someone else's file keeps the permissions it had.
                fs::metadata(path).map_or(0o600, |meta| meta.permissions().mode() & 0o777)
            });
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|e| format!("could not save {}: {e}", path.display()))
}

#[tauri::command]
fn get_asset_pack_path(state: State<'_, BeanState>) -> Option<String> {
    state.asset_pack_path.lock().ok().and_then(|s| s.clone())
}

// The helper retries while Claude builds its accessibility tree; run it off the
// main thread so Bean's window stays responsive.
#[tauri::command]
async fn get_connection_status(app: AppHandle) -> Result<ClaudeEvent, String> {
    let output = Command::new(resolve_sidecar_path(&app)?)
        .arg("--connection-status")
        .output()
        .map_err(|e| format!("could not inspect Claude: {e}"))?;
    if !output.status.success() {
        return Err(format!("Claude helper exited with {}", output.status));
    }
    // There can be several installed Claude hosts; prefer a readable one.
    let events: Vec<ClaudeEvent> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    events
        .iter()
        .find(|event| event.status != "unavailable")
        .or_else(|| events.first())
        .cloned()
        .ok_or_else(|| "Claude helper did not return connection status".into())
}

#[tauri::command]
fn open_claude() -> Result<(), String> {
    Command::new("/usr/bin/open")
        .args(["-b", "com.anthropic.claudefordesktop"])
        .status()
        .map_err(|e| format!("could not open Claude Desktop: {e}"))?
        .success()
        .then_some(())
        .ok_or_else(|| "Claude Desktop is not installed".into())
}

#[tauri::command]
fn open_accessibility_settings() -> Result<(), String> {
    Command::new("/usr/bin/open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .status()
        .map_err(|e| format!("could not open Accessibility settings: {e}"))?
        .success()
        .then_some(())
        .ok_or_else(|| "could not open Accessibility settings".into())
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn drag_window(app: AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or("main window is unavailable")?;
    window
        .start_dragging()
        .map_err(|e| format!("could not drag Bean: {e}"))
}

fn window_size(compact: bool, scale: f64) -> (f64, f64) {
    if !compact {
        // Tall enough for the setup screen with its longest error and the
        // Reset permission link; macOS hides the scrollbar that says "more".
        return (360.0, 460.0);
    }
    // Bean's size setting scales her 140 px box from her feet; grow the window
    // by the same amount so she never overlaps her speech bubble. A small Bean
    // keeps the usual height: the bubble does not shrink with her, and a
    // shorter window pushes it underneath the top bar.
    (272.0, 248.0 + 140.0 * (scale.clamp(1.0, 2.0) - 1.0))
}

#[tauri::command]
fn set_window_mode(app: AppHandle, compact: bool, scale: Option<f64>) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or("main window is unavailable")?;
    let (width, height) = window_size(compact, scale.unwrap_or(1.0));
    window
        .set_size(Size::Logical(LogicalSize::new(width, height)))
        .map_err(|e| format!("could not resize Bean: {e}"))
}

#[tauri::command]
fn set_always_on_top(app: AppHandle, on_top: bool) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or("main window is unavailable")?;
    window
        .set_always_on_top(on_top)
        .map_err(|e| format!("could not change Bean's window level: {e}"))?;
    follow_all_spaces(&window, on_top);
    Ok(())
}

/// Keeps Bean on every desktop and over full-screen apps, so she follows
/// you when you swipe between Spaces.
#[cfg(target_os = "macos")]
fn follow_all_spaces(window: &tauri::WebviewWindow, on_top: bool) {
    let target = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Ok(ns_window) = target.ns_window() {
            // SAFETY: Tauri hands back Bean's live NSWindow, and this runs on
            // the main thread as AppKit requires.
            unsafe { macos_spaces::follow_all_spaces(ns_window, on_top) };
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn follow_all_spaces(_window: &tauri::WebviewWindow, _on_top: bool) {}

#[tauri::command]
fn reset_window_position(app: AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or("main window is unavailable")?;
    window
        .show()
        .and_then(|_| window.center())
        .map_err(|e| format!("could not move Bean: {e}"))?;
    sync_visibility_item(&app);
    Ok(())
}

/// Bean's window reports pause changes so the menu bar item reads correctly.
#[tauri::command]
fn set_tray_state(app: AppHandle, paused: bool) -> Result<(), String> {
    let items = app.state::<TrayItems>();
    items
        .pause
        .set_text(if paused {
            "Resume Monitoring"
        } else {
            "Pause Monitoring"
        })
        .map_err(|e| format!("could not update the menu bar: {e}"))
}

fn sync_visibility_item(app: &AppHandle) {
    let visible = app
        .get_webview_window("main")
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(true);
    if let Some(items) = app.try_state::<TrayItems>() {
        let _ = items
            .visibility
            .set_text(if visible { "Hide Bean" } else { "Show Bean" });
    }
}

fn open_settings_window(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("settings") {
        window.show()?;
        window.unminimize()?;
        return window.set_focus();
    }
    // The same page as Bean's window; it renders Settings for this label.
    let window = WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("index.html".into()))
        .title("Bean Settings")
        .inner_size(720.0, 560.0)
        .min_inner_size(600.0, 460.0)
        .center()
        .focused(true)
        .build()?;
    window.set_focus()
}

fn toggle_bean_visibility(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("main") {
        if window.is_visible()? {
            window.hide()?;
        } else {
            window.show()?;
        }
    }
    sync_visibility_item(app);
    Ok(())
}

/// Writes what the helper can read from Claude's window (control labels
/// only, no message text) to the Desktop and opens it, so a person can send
/// it along when Bean misreads Claude.
fn save_diagnostics(app: &AppHandle) -> Result<(), String> {
    let sidecar = resolve_sidecar_path(app)?;
    let output = Command::new(&sidecar)
        .arg("--diagnose")
        .output()
        .map_err(|e| format!("could not run the Accessibility helper: {e}"))?;
    let mut report = format!(
        "Bean {}\nHelper: {}\n\n",
        app.package_info().version,
        sidecar.display()
    );
    report.push_str(&String::from_utf8_lossy(&output.stdout));
    if !output.stderr.is_empty() {
        report.push_str("\nErrors:\n");
        report.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    let home = std::env::var_os("HOME").ok_or("home directory is unavailable")?;
    let path = PathBuf::from(home)
        .join("Desktop")
        .join("Bean Diagnostics.txt");
    fs::write(&path, report).map_err(|e| format!("could not save diagnostics: {e}"))?;
    Command::new("/usr/bin/open")
        .arg(&path)
        .status()
        .map_err(|e| format!("could not open diagnostics: {e}"))?;
    Ok(())
}

/// Bean's icon in the macOS menu bar, with Settings, Pause, Show/Hide and Quit.
fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, Some("CmdOrCtrl+,"))?;
    let pause = MenuItem::with_id(app, "pause", "Pause Monitoring", true, None::<&str>)?;
    let visibility = MenuItem::with_id(app, "visibility", "Hide Bean", true, None::<&str>)?;
    let diagnostics = MenuItem::with_id(
        app,
        "diagnostics",
        "Save Diagnostics to Desktop",
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Quit Bean", true, Some("CmdOrCtrl+Q"))?;
    let menu = Menu::with_items(
        app,
        &[
            &settings,
            &PredefinedMenuItem::separator(app)?,
            &pause,
            &visibility,
            &PredefinedMenuItem::separator(app)?,
            &diagnostics,
            &quit,
        ],
    )?;
    TrayIconBuilder::with_id("bean")
        .icon(Image::from_bytes(include_bytes!("../icons/tray.png"))?)
        // A template image follows the menu bar's light or dark appearance.
        .icon_as_template(true)
        .tooltip("Bean")
        .menu(&menu)
        .on_menu_event(|app, event| {
            let result = match event.id.as_ref() {
                "settings" => open_settings_window(app),
                "pause" => app.emit_to("main", "bean-tray-action", "toggle-pause"),
                "visibility" => toggle_bean_visibility(app),
                "diagnostics" => {
                    let app = app.clone();
                    thread::spawn(move || {
                        if let Err(error) = save_diagnostics(&app) {
                            eprintln!("Bean diagnostics failed: {error}");
                        }
                    });
                    Ok(())
                }
                "quit" => {
                    app.exit(0);
                    Ok(())
                }
                _ => Ok(()),
            };
            if let Err(error) = result {
                eprintln!("Bean menu bar action failed: {error}");
            }
        })
        .build(app)?;
    app.manage(TrayItems { pause, visibility });
    Ok(())
}

fn resolve_sidecar_path(app: &AppHandle) -> Result<PathBuf, String> {
    let mut candidates = Vec::new();

    // Tauri's resource directory differs between a development run and a macOS
    // app bundle. Keep these locations for both cases.
    if let Ok(resources) = app.path().resource_dir() {
        candidates.push(resources.join("helpers").join("bean-claude-observer"));
        candidates.push(resources.join("bean-claude-observer"));
        if let Some(contents) = resources.parent() {
            candidates.push(contents.join("MacOS").join("bean-claude-observer"));
        }
    }

    // `externalBin` is packaged next to the main executable in a macOS DMG.
    // Resolve from the live executable rather than assuming a Resources folder:
    // a minimal bundle need not contain one at all.
    if let Ok(executable) = std::env::current_exe() {
        if let Some(executable_dir) = executable.parent() {
            candidates.push(executable_dir.join("bean-claude-observer"));
        }
    }

    if let Some(path) = candidates.iter().find(|path| path.exists()) {
        return Ok(path.clone());
    }
    Err(format!(
        "bundled Accessibility helper was not found; checked {candidates:?}"
    ))
}

fn main() {
    #[allow(unused_mut)]
    let mut app = tauri::Builder::default()
        .manage(BeanState::default())
        .invoke_handler(tauri::generate_handler![
            start_observer,
            stop_observer,
            get_observer_status,
            set_asset_pack_path,
            get_asset_pack_path,
            request_accessibility_permission,
            reset_accessibility_permission,
            install_claude_code_hooks,
            get_connection_status,
            open_claude,
            open_accessibility_settings,
            drag_window,
            set_window_mode,
            set_always_on_top,
            reset_window_position,
            set_tray_state,
            quit_app
        ])
        .setup(|app| {
            if let Some(main_window) = app.get_webview_window("main") {
                let _ = main_window.set_always_on_top(true);
                follow_all_spaces(&main_window, true);
            }
            build_tray(app.handle())?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");
    // A menu-bar-only app may place its windows over other apps' full-screen
    // Spaces; a regular Dock app may not. Set it before launch finishes, or
    // macOS keeps Bean on the Space where she first appeared.
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    app.run(|app, event| {
        if let tauri::RunEvent::Exit = event {
            let _ = stop_supervised_observer(&app.state::<BeanState>().observer);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hook_install_preserves_other_commands_and_is_idempotent() {
        let mut settings = json!({"model": "sonnet", "hooks": {"Stop": [{"matcher": "", "hooks": [
            {"type": "command", "command": "echo keep-me"},
            {"type": "command", "command": "\"$HOME/.claude/bean-claude-code-hook.sh\" completed"}
        ]}]}});
        update_claude_hooks(&mut settings, true).unwrap();
        let first = settings.clone();
        update_claude_hooks(&mut settings, true).unwrap();
        assert_eq!(settings, first);
        assert_eq!(settings["model"], "sonnet");
        assert_eq!(
            settings["hooks"]["Stop"][0]["hooks"][0]["command"],
            "echo keep-me"
        );
        assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 2);
    }
    #[test]
    fn rejects_malformed_hook_configuration() {
        assert!(update_claude_hooks(&mut json!({"hooks": []}), true).is_err());
        assert!(update_claude_hooks(&mut json!({"hooks": {"Stop": {}}}), true).is_err());
    }

    #[test]
    fn interrupt_hook_follows_the_installed_claude_code() {
        let mut settings = json!({});
        update_claude_hooks(&mut settings, true).unwrap();
        assert_eq!(
            settings["hooks"]["Interrupt"][0]["hooks"][0]["command"],
            "\"$HOME/.claude/bean-claude-code-hook.sh\" idle"
        );
        update_claude_hooks(&mut settings, false).unwrap();
        assert!(settings["hooks"].get("Interrupt").is_none());
        assert!(settings["hooks"].get("Stop").is_some());

        let own = json!([{"matcher": "", "hooks": [{"type": "command", "command": "echo mine"}]}]);
        let mut settings = json!({"hooks": {"Interrupt": own.clone()}});
        update_claude_hooks(&mut settings, false).unwrap();
        assert_eq!(settings["hooks"]["Interrupt"], own);
    }

    #[test]
    fn reads_claude_code_versions() {
        assert_eq!(parse_version("2.1.335 (Claude Code)\n"), Some((2, 1, 335)));
        assert_eq!(parse_version("2.1.400-beta.1"), Some((2, 1, 400)));
        assert_eq!(parse_version("command not found"), None);
        assert_eq!(parse_version(""), None);
        assert!((2, 1, 99) < INTERRUPT_HOOK_SINCE);
    }

    #[test]
    fn window_never_shrinks_below_the_bubble() {
        assert_eq!(window_size(true, 1.0), (272.0, 248.0));
        assert_eq!(window_size(true, 0.8), (272.0, 248.0));
        assert_eq!(window_size(true, 1.25), (272.0, 283.0));
        assert!(window_size(false, 1.0).1 > 370.0);
    }

    #[cfg(unix)]
    fn script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bean-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn interrupt_hook_needs_every_installed_claude_code_to_know_it() {
        let dir = test_dir("versions");
        let (new, old, broken) = (dir.join("new"), dir.join("old"), dir.join("broken"));
        script(&new, "echo '2.1.335 (Claude Code)'");
        script(&old, "echo '2.1.334 (Claude Code)'");
        script(&broken, "exit 1");
        let missing = dir.join("missing");
        assert!(supports_interrupt_hook(&[new.clone(), missing.clone()]));
        assert!(!supports_interrupt_hook(&[new.clone(), old]));
        assert!(!supports_interrupt_hook(&[new, broken]));
        assert!(!supports_interrupt_hook(&[missing]));
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn hook_install_keeps_a_linked_settings_file_and_its_order() {
        let home = test_dir("settings");
        let dotfiles = home.join("dotfiles");
        fs::create_dir_all(&dotfiles).unwrap();
        fs::create_dir_all(home.join(".claude")).unwrap();
        let real = dotfiles.join("settings.json");
        fs::write(&real, "{\"zeta\": 1, \"alpha\": 2}").unwrap();
        let link = home.join(".claude/settings.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        write_claude_code_hooks(&home, Path::new("/tmp/helper"), false, true).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        let saved = fs::read_to_string(&real).unwrap();
        assert!(saved.contains("bean-claude-code-hook.sh"));
        assert!(saved.find("zeta").unwrap() < saved.find("alpha").unwrap());

        // Already installed: the file is not written again.
        let compact = serde_json::from_str::<Value>(&saved).unwrap().to_string();
        fs::write(&real, &compact).unwrap();
        write_claude_code_hooks(&home, Path::new("/tmp/helper"), false, true).unwrap();
        assert_eq!(fs::read_to_string(&real).unwrap(), compact);
        let _ = fs::remove_dir_all(home);
    }

    #[cfg(unix)]
    #[test]
    fn hook_install_accepts_an_empty_file_and_never_touches_a_broken_one() {
        use std::os::unix::fs::PermissionsExt;
        let home = test_dir("empty");
        fs::create_dir_all(home.join(".claude")).unwrap();
        let path = home.join(".claude/settings.json");
        fs::write(&path, "\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_claude_code_hooks(&home, Path::new("/tmp/helper"), false, false).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("SessionEnd"));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );

        fs::write(&path, "{ broken").unwrap();
        assert!(write_claude_code_hooks(&home, Path::new("/tmp/helper"), false, false).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ broken");
        let _ = fs::remove_dir_all(home);
    }

    #[cfg(unix)]
    #[test]
    fn hook_script_only_runs_while_bean_is_watching() {
        let home = test_dir("hook's script");
        let helper = home.join("bean-claude-observer");
        let seen = home.join("seen");
        // As the observer it waits; as a hook it records what it was given.
        script(
            &helper,
            &format!(
                "if [ \"$1\" = --mode ]; then exec sleep 30; fi\necho \"$@\" >> \"{}\"",
                seen.display()
            ),
        );
        write_claude_code_hooks(&home, &helper, true, false).unwrap();
        // Look for this test's own observer, not a real Bean on this machine.
        let hook = home.join(".claude/bean-claude-code-hook.sh");
        let marker = format!("observe-{}", std::process::id());
        let body = fs::read_to_string(&hook).unwrap();
        assert!(body.contains("bean-claude-observer --mode observe'"));
        fs::write(
            &hook,
            body.replace("--mode observe'", &format!("--mode {marker}'")),
        )
        .unwrap();

        let run = || Command::new(&hook).arg("working").status().unwrap();
        assert!(run().success());
        assert!(
            !seen.exists(),
            "nothing may be queued while Bean is not watching"
        );

        let watcher = home.join("watcher");
        // Keeps the observer's arguments visible to pgrep, as the real one does.
        script(&watcher, "sleep 30");
        let mut observer = Command::new("/bin/sh")
            .arg(&watcher)
            .arg(format!("bean-claude-observer --mode {marker}"))
            .spawn()
            .unwrap();
        thread::sleep(Duration::from_millis(300));
        assert!(run().success());
        let _ = observer.kill();
        let _ = observer.wait();
        assert_eq!(
            fs::read_to_string(&seen).unwrap().trim(),
            "--claude-code-hook working content"
        );
        let _ = fs::remove_dir_all(home);
    }

    #[cfg(unix)]
    #[test]
    fn observer_restarts_an_exited_helper_until_stopped() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;

        let dir = std::env::temp_dir().join(format!("bean-observer-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let helper = dir.join("helper");
        fs::write(
            &helper,
            "#!/bin/sh\necho '{\"source\":\"chat\",\"session\":null,\"status\":\"idle\",\"timestamp\":\"2026-09-30T00:00:00Z\"}'\n",
        )
        .unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();

        let observer = Arc::new(ObserverState::default());
        let (sender, receiver) = mpsc::channel();
        let started = start_supervised_observer(&observer, helper.clone(), move |event| {
            let _ = sender.send(event.status);
        });
        assert_eq!(started.unwrap(), "started");
        // The helper exits after one event, so a second event means it was relaunched.
        for _ in 0..2 {
            let status = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(status, "idle");
        }
        assert_eq!(
            start_supervised_observer(&observer, helper, |_| {}).unwrap(),
            "already_running"
        );

        stop_supervised_observer(&observer).unwrap();
        while receiver.recv_timeout(Duration::from_millis(1_500)).is_ok() {}
        assert!(receiver.recv_timeout(Duration::from_secs(2)).is_err());
        assert_eq!(observer.active_generation.load(Ordering::SeqCst), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn observer_start_reports_a_missing_helper() {
        let observer = Arc::new(ObserverState::default());
        let missing = std::env::temp_dir().join("bean-observer-missing-helper");
        assert!(start_supervised_observer(&observer, missing, |_| {}).is_err());
        assert_eq!(observer.active_generation.load(Ordering::SeqCst), 0);
    }
}
