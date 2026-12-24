//! Language server that shows Claude and Codex plan usage in Zed's status bar.
//!
//! Zed extensions can't add UI, but Zed's activity indicator shows LSP
//! work-done progress. The server keeps one progress item open and updates
//! its message with the current usage.

mod cache;
mod format;
mod http;
mod keyring;
mod logging;
mod paths;
mod process;
mod providers;
mod settings;
mod tools;
mod usage;

use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use serde_json::{Value, json};

use cache::Cache;
use providers::{FetchContext, Location, UsageProvider};
use settings::Settings;
use usage::now_secs;

const PROGRESS_TOKEN: &str = "plan-usage";
const PROGRESS_TITLE: &str = "Usage";
const PROGRESS_CREATE_ID: &str = "plan-usage/progress-create";
const CONFIGURATION_ID: &str = "plan-usage/configuration";
/// How often each server re-reads the shared cache. Fetches still happen
/// only once per refresh interval.
const TICK: Duration = Duration::from_secs(15);
/// Start the progress item even if Zed never answers the create request.
const PROGRESS_READY_TIMEOUT: Duration = Duration::from_secs(10);

enum Event {
    Settings(Box<Settings>),
    ProgressReady,
}

fn main() {
    paths::init_data_dir(std::env::args().skip(1));
    logging::init(logging::default_dir(), logging::Level::Info);
    std::panic::set_hook(Box::new(|info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        logging::error(&format!("panic: {info}\n{backtrace}"));
    }));
    if let Err(err) = run() {
        logging::error(&format!("fatal: {err}"));
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (connection, _io_threads) = Connection::stdio();
    let (init_id, init_params) = connection.initialize_start()?;
    let settings = Settings::from_value(init_params.get("initializationOptions"));
    logging::set_level(settings.log_level);
    let client = &init_params["clientInfo"];
    logging::info(&format!(
        "started v{} ({} {}) for {} {} in {}; {}; cache {}, log {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        client["name"].as_str().unwrap_or("unknown client"),
        client["version"].as_str().unwrap_or(""),
        init_params["rootUri"].as_str().unwrap_or("no project"),
        settings.summary(),
        Cache::default_dir().display(),
        logging::log_path().map_or("none".into(), |p| p.display().to_string()),
    ));
    connection.initialize_finish(
        init_id,
        json!({
            "capabilities": {},
            "serverInfo": { "name": "plan-usage", "version": env!("CARGO_PKG_VERSION") },
        }),
    )?;

    let (events, events_rx) = mpsc::channel();
    let sender = connection.sender.clone();
    thread::spawn(move || Poller::new(sender, settings).run(events_rx));

    connection.sender.send(Message::Request(Request::new(
        RequestId::from(PROGRESS_CREATE_ID.to_owned()),
        "window/workDoneProgress/create".into(),
        json!({ "token": PROGRESS_TOKEN }),
    )))?;

    for message in &connection.receiver {
        match message {
            Message::Request(request) => {
                if request.method == "shutdown" {
                    logging::info("shutting down");
                    send_progress(&connection.sender, json!({ "kind": "end" }));
                }
                if connection.handle_shutdown(&request)? {
                    break;
                }
                connection.sender.send(Message::Response(Response::new_err(
                    request.id,
                    ErrorCode::MethodNotFound as i32,
                    format!("unsupported request: {}", request.method),
                )))?;
            }
            Message::Response(response) => {
                if response.id == RequestId::from(PROGRESS_CREATE_ID.to_owned()) {
                    let _ = events.send(Event::ProgressReady);
                } else if response.id == RequestId::from(CONFIGURATION_ID.to_owned())
                    && let Some(config) = response.response_result.as_ref().ok().and_then(|r| r.get(0))
                {
                    let _ = events.send(Event::Settings(Box::new(Settings::from_value(Some(config)))));
                }
            }
            Message::Notification(notification) => match notification.method.as_str() {
                "workspace/didChangeConfiguration" => {
                    match notification.params.get("settings").filter(|s| s.is_object()) {
                        Some(config) => {
                            let _ = events.send(Event::Settings(Box::new(Settings::from_value(Some(config)))));
                        }
                        // No settings in the notification: ask for them.
                        None => connection.sender.send(Message::Request(Request::new(
                            RequestId::from(CONFIGURATION_ID.to_owned()),
                            "workspace/configuration".into(),
                            json!({ "items": [{ "section": "plan-usage" }] }),
                        )))?,
                    }
                }
                "exit" => break,
                _ => {}
            },
        }
    }
    // The poller holds a sender, so the IO threads won't finish on their own.
    std::process::exit(0);
}

fn send_progress(sender: &Sender<Message>, value: Value) {
    let _ = sender.send(Message::Notification(Notification::new(
        "$/progress".into(),
        json!({ "token": PROGRESS_TOKEN, "value": value }),
    )));
}

struct Poller {
    sender: Sender<Message>,
    settings: Settings,
    cache: Cache,
    /// `--version` output per binary, looked up once.
    versions: std::collections::HashMap<String, String>,
    /// Last logged description of each CLI's location, to log changes.
    tool_descriptions: std::collections::HashMap<&'static str, String>,
    progress_ready: bool,
    progress_begun: bool,
    last_message: String,
}

impl Poller {
    fn new(sender: Sender<Message>, settings: Settings) -> Poller {
        Poller {
            sender,
            settings,
            cache: Cache::new(Cache::default_dir()),
            versions: Default::default(),
            tool_descriptions: Default::default(),
            progress_ready: false,
            progress_begun: false,
            last_message: String::new(),
        }
    }

    fn run(mut self, events: mpsc::Receiver<Event>) {
        let started = Instant::now();
        loop {
            // A bug in one poll shouldn't freeze the status bar for good. The
            // panic hook has already logged it.
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.tick())).is_err() {
                logging::error("poll failed with a panic; retrying at the next tick");
            }
            let wait = if self.progress_ready {
                TICK
            } else {
                PROGRESS_READY_TIMEOUT.saturating_sub(started.elapsed())
            };
            match events.recv_timeout(wait) {
                Ok(Event::Settings(settings)) => {
                    let settings = *settings;
                    if settings != self.settings {
                        logging::set_level(settings.log_level);
                        logging::info(&format!("settings updated: {}", settings.summary()));
                    }
                    self.settings = settings;
                }
                Ok(Event::ProgressReady) => self.progress_ready = true,
                Err(RecvTimeoutError::Timeout) => {
                    if !self.progress_ready {
                        logging::warn("no reply to workDoneProgress/create; starting progress anyway");
                        self.progress_ready = true;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn tick(&mut self) {
        let now = now_secs();
        let settings = self.settings.clone();
        // Where each provider's CLI and credentials are. Log it when it changes.
        let located: Vec<(&dyn UsageProvider, Location)> = providers::ALL
            .iter()
            .filter(|p| p.enabled(&settings))
            .map(|p| (*p, p.locate(&settings)))
            .collect();
        for (provider, location) in &located {
            if self.tool_descriptions.get(provider.id()) != Some(&location.description) {
                logging::info(&format!("{}: {}", provider.name(), location.description));
                self.tool_descriptions.insert(provider.id(), location.description.clone());
            }
        }
        let versions = &mut self.versions;
        // Shown with errors so people know where to look, unless logging is off.
        let log_path = logging::log_path()
            .filter(|_| logging::enabled(logging::Level::Error))
            .map(|path| paths::display(&path));

        let result = self.cache.with_lock(|state| {
            for (provider, location) in &located {
                let source = &location.source;
                let entry = state.providers.entry(provider.id().to_owned()).or_default();
                if !entry.needs_fetch(source, provider.refresh_interval(&settings), now) {
                    continue;
                }
                let helper_allowed = entry.source != *source
                    || entry
                        .helper_at
                        .is_none_or(|at| now - at >= usage::HELPER_MIN_INTERVAL_SECS);
                let fetch_started = Instant::now();
                let mut ctx = FetchContext::new(entry.usage.as_ref(), entry.absent && entry.source == *source, helper_allowed, versions);
                let fetched = provider.fetch(&settings, location, &mut ctx);
                let via = if fetched.started_helper {
                    format!(" {}", provider.helper_note())
                } else {
                    String::new()
                };
                let outcome = match &fetched.result {
                    Ok(usage) => format!(
                        "fetched{via}{} in {} ms",
                        usage.source_note.as_ref().map_or(String::new(), |n| format!(" (from {n})")),
                        fetch_started.elapsed().as_millis()
                    ),
                    Err(err) => format!("{err:?}{via} in {} ms", fetch_started.elapsed().as_millis()),
                };
                let before = entry.status();
                let slowdown_before = entry.slowdown;
                entry.record(source, fetched.result, now_secs());
                let after = entry.status();
                if entry.slowdown != slowdown_before {
                    let interval = provider.refresh_interval(&settings);
                    logging::info(&format!(
                        "{}: {} rate limits; fetching every {}s instead of {interval}s",
                        provider.name(),
                        if entry.slowdown > slowdown_before { "more" } else { "fewer" },
                        entry.effective_interval(interval),
                    ));
                }
                // Log every fetch at debug, but only changes at info, so the
                // log stays readable over days.
                if before != after || fetched.started_helper {
                    let level = match &entry.error {
                        Some(_) => logging::Level::Warn,
                        None => logging::Level::Info,
                    };
                    logging::log(level, &format!("{}: {before} -> {after}: {outcome}", provider.name()));
                } else {
                    logging::debug(&format!("{}: {outcome}", provider.name()));
                }
                if fetched.started_helper {
                    entry.helper_at = Some(now);
                }
            }
            let alerts = format::collect_alerts(state, &settings, now);
            let mut message = format::bar_message(state, &settings, now);
            message.extend(format::error_details(state, &settings, log_path.as_deref()));
            (message, alerts)
        });

        let (message, alerts) = match result {
            Ok(result) => result,
            Err(err) => {
                logging::error(&format!("cache error: {err}"));
                let log = log_path.as_deref().map(|path| format!(" (log: {path})")).unwrap_or_default();
                (format!("cache error: {err}{log}"), Vec::new())
            }
        };

        if settings.alerts {
            for alert in alerts {
                let kind = if alert.level >= 2 { 1 } else { 2 }; // LSP MessageType: 1 error, 2 warning
                let _ = self.sender.send(Message::Notification(Notification::new(
                    "window/showMessage".into(),
                    json!({ "type": kind, "message": alert.text }),
                )));
            }
        }

        if !self.progress_ready {
            return;
        }
        if !self.progress_begun {
            send_progress(
                &self.sender,
                json!({ "kind": "begin", "title": PROGRESS_TITLE, "cancellable": false, "message": message }),
            );
            self.progress_begun = true;
        } else if message != self.last_message {
            send_progress(&self.sender, json!({ "kind": "report", "message": message }));
        }
        self.last_message = message;
    }
}
