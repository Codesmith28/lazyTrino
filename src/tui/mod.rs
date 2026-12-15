// Copyright 2026 Sarthak Siddhpura
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

mod draw;
pub mod handler;
pub mod theme;

use anyhow::Result;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyEventKind, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
        supports_keyboard_enhancement,
    },
};
use ratatui::Terminal;
use std::io::stdout;

use crate::app::App;

mod screens {
    pub mod actions;
    pub mod applied_filters_modal;
    pub mod catalog;
    pub mod column_modal;
    pub mod connect;
    pub mod drilldown;
    pub mod export_modal;
    pub mod filter_modal;
    pub mod help;
    pub mod modal;
    pub mod partition_tree;
    pub mod query_inspector;
    pub mod results;
    pub mod saved_views_modal;
    pub mod schema;
    pub mod table;
    pub mod vertical_schema;
}

/// Set once the kitty keyboard flags were pushed, so they are popped on exit.
static KEYBOARD_ENHANCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Puts the terminal back the way the shell expects it. Used by the panic
/// hook: without it a crash leaves raw mode, mouse reporting and the kitty
/// keyboard protocol on, and the shell fills with escape-sequence garbage.
fn restore_terminal() {
    let mut out = stdout();
    if KEYBOARD_ENHANCED.swap(false, std::sync::atomic::Ordering::SeqCst) {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = disable_raw_mode();
    let _ = execute!(
        out,
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste,
        crossterm::cursor::Show
    );
}

/// Restores the terminal before the default hook prints the panic message,
/// so the message is readable and the shell keeps working.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

pub async fn run(app: &mut App) -> Result<()> {
    install_panic_hook();
    enable_raw_mode()?;
    let mut stderr = stdout();
    execute!(
        stderr,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;

    // On terminals speaking the kitty keyboard protocol, ask for unambiguous
    // key reports. Without this Ctrl+Shift+C is indistinguishable from Ctrl+C
    // (which quits) and Cmd+C is never reported at all. Unsupported terminals
    // are left untouched.
    let enhanced_keys = supports_keyboard_enhancement().unwrap_or(false);
    if enhanced_keys {
        execute!(
            stderr,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        KEYBOARD_ENHANCED.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    let backend = ratatui::backend::CrosstermBackend::new(stderr);
    let mut terminal = Terminal::new(backend)?;

    let res = run_loop(&mut terminal, app).await;

    if KEYBOARD_ENHANCED.swap(false, std::sync::atomic::Ordering::SeqCst) {
        let _ = execute!(terminal.backend_mut(), PopKeyboardEnhancementFlags);
    }
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste
    )?;
    terminal.show_cursor()?;

    res
}

async fn run_loop(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
) -> Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<handler::AsyncResult>();

    if app.auto_connect {
        let url = app.config.url.clone();
        let user = app.config.user.clone();
        let password = app.config.password.clone();
        handler::dispatch_command(
            app,
            handler::Command::Connect {
                url,
                user,
                password,
            },
            &tx,
        );
    }

    loop {
        app.frame_count += 1;

        while let Ok(result) = rx.try_recv() {
            if let Some(cmd) = handler::handle_async_result(app, result) {
                handler::dispatch_command(app, cmd, &tx);
            }
        }

        app.sync_search_scope();
        let frame = terminal.draw(|frame| draw::ui(frame, app))?;
        app.last_frame = frame.buffer.clone();

        if app.should_quit {
            break Ok(());
        }

        let poll_timeout = if app.loading || app.restore.is_some() {
            std::time::Duration::from_millis(33)
        } else {
            std::time::Duration::from_millis(100)
        };

        if event::poll(poll_timeout)? {
            match event::read()? {
                Event::Key(key) => {
                    if key.kind != KeyEventKind::Press {
                        continue;
                    }

                    let cmd = handler::handle_key_sync(app, key);
                    if let Some(cmd) = cmd {
                        handler::dispatch_command(app, cmd, &tx);
                    }
                }
                Event::Mouse(mouse) => {
                    let cmd = handler::handle_mouse_sync(app, mouse);
                    if let Some(cmd) = cmd {
                        handler::dispatch_command(app, cmd, &tx);
                    }
                }
                Event::Paste(text) => {
                    let cmd = handler::handle_paste_sync(app, text);
                    if let Some(cmd) = cmd {
                        handler::dispatch_command(app, cmd, &tx);
                    }
                }
                _ => {}
            }
        }
    }
}
