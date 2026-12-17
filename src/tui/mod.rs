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

const MAX_EVENT_BATCH: usize = 32;
const SPINNER_TICK: std::time::Duration = std::time::Duration::from_millis(80);
const IDLE_POLL: std::time::Duration = std::time::Duration::from_millis(100);
const COPIED_TOAST_TTL: std::time::Duration = std::time::Duration::from_secs(2);

fn is_mouse_move(ev: &Event) -> bool {
    matches!(
        ev,
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            ..
        })
    )
}

fn push_coalesced_event(events: &mut Vec<Event>, ev: Event) {
    if is_mouse_move(&ev) && events.last().is_some_and(is_mouse_move) {
        if let Some(last) = events.last_mut() {
            *last = ev;
        }
        return;
    }
    if matches!(ev, Event::Resize(_, _)) && matches!(events.last(), Some(Event::Resize(_, _))) {
        if let Some(last) = events.last_mut() {
            *last = ev;
        }
        return;
    }
    events.push(ev);
}

fn process_event(
    app: &mut App,
    ev: Event,
    tx: &tokio::sync::mpsc::UnboundedSender<handler::AsyncResult>,
) -> bool {
    match ev {
        Event::Key(key) => {
            if key.kind != KeyEventKind::Press {
                return false;
            }
            if let Some(cmd) = handler::handle_key_sync(app, key) {
                handler::dispatch_command(app, cmd, tx);
            }
            true
        }
        Event::Mouse(mouse) => {
            if let Some(cmd) = handler::handle_mouse_sync(app, mouse) {
                handler::dispatch_command(app, cmd, tx);
            }
            true
        }
        Event::Paste(text) => {
            if let Some(cmd) = handler::handle_paste_sync(app, text) {
                handler::dispatch_command(app, cmd, tx);
            }
            true
        }
        Event::Resize(_, _) => true,
        _ => false,
    }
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

    let mut needs_redraw = true;
    let mut last_spinner_draw = std::time::Instant::now();

    loop {
        while let Ok(result) = rx.try_recv() {
            needs_redraw = true;
            if let Some(cmd) = handler::handle_async_result(app, result) {
                handler::dispatch_command(app, cmd, &tx);
            }
        }

        if app
            .copied_toast
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= COPIED_TOAST_TTL)
        {
            app.copied_toast = None;
            needs_redraw = true;
        }
        if app.notice_toast.as_ref().is_some_and(|n| !n.is_active()) {
            app.notice_toast = None;
            needs_redraw = true;
        }

        let animating = app.loading || app.restore.is_some();
        if animating && last_spinner_draw.elapsed() >= SPINNER_TICK {
            needs_redraw = true;
        }

        if app.should_quit {
            break Ok(());
        }

        if needs_redraw {
            app.frame_count += 1;
            app.sync_search_scope();
            let frame = terminal.draw(|frame| draw::ui(frame, app))?;
            app.last_frame = frame.buffer.clone();
            needs_redraw = false;
            last_spinner_draw = std::time::Instant::now();

            if app.should_quit {
                break Ok(());
            }
        }

        let poll_timeout = if animating {
            SPINNER_TICK.saturating_sub(last_spinner_draw.elapsed())
        } else {
            IDLE_POLL
        };

        if event::poll(poll_timeout)? {
            let mut events = Vec::new();
            push_coalesced_event(&mut events, event::read()?);

            let mut raw_count = 1usize;
            while raw_count < MAX_EVENT_BATCH && event::poll(std::time::Duration::ZERO)? {
                raw_count += 1;
                push_coalesced_event(&mut events, event::read()?);
            }

            for ev in events {
                if process_event(app, ev, &tx) {
                    needs_redraw = true;
                }
                if app.should_quit {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };

    fn move_event(col: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn key_event(c: char) -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
    }

    #[test]
    fn coalesces_consecutive_mouse_moves_and_resizes_without_dropping_keys() {
        let mut events = Vec::new();
        push_coalesced_event(&mut events, move_event(1, 1));
        push_coalesced_event(&mut events, move_event(2, 2));
        push_coalesced_event(&mut events, move_event(3, 3));
        push_coalesced_event(&mut events, key_event('j'));
        push_coalesced_event(
            &mut events,
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 3,
                row: 3,
                modifiers: KeyModifiers::NONE,
            }),
        );
        push_coalesced_event(&mut events, move_event(4, 4));
        push_coalesced_event(&mut events, Event::Resize(80, 24));
        push_coalesced_event(&mut events, Event::Resize(120, 40));
        push_coalesced_event(&mut events, Event::Paste("abc".to_string()));

        assert_eq!(events.len(), 6);
        assert_eq!(events[0], move_event(3, 3));
        assert_eq!(events[1], key_event('j'));
        assert!(matches!(
            events[2],
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                ..
            })
        ));
        assert_eq!(events[3], move_event(4, 4));
        assert_eq!(events[4], Event::Resize(120, 40));
        assert_eq!(events[5], Event::Paste("abc".to_string()));
    }
}
