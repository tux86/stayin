//! Drawing a model. Pure: the same model always draws the same screen.

use jiff::{SignedDuration, Timestamp};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Padding, Paragraph, Row, Table, Wrap};

use super::model::{AddView, CodeView, LoginView, Model, Screen, Tone, choice_matches};
use crate::core::session::{self, KEPT_MARKER, Login, Session, Status};
use crate::core::settings::{LEAD_MINUTES_MAX, LEAD_MINUTES_MIN};
use crate::core::timefmt::{clock, countdown, time_left};

/// From this width the details sit beside the list instead of replacing it.
pub const WIDE_WIDTH: u16 = 100;
const DETAILS_WIDTH: u16 = 46;
const BAR_WIDTH: usize = 8;
/// Room for the long generated names the add-session wizard suggests.
const MAX_NAME_WIDTH: usize = 42;
/// A lifetime bar is full at an hour or more: the usual life of role credentials.
const BAR_FULL_SECONDS: i64 = 3600;

const ACCENT: Color = Color::Cyan;
const BRAND: Color = Color::Green;

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn bold(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

fn panel(title: impl Into<String>, color: Color) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(Span::styled(format!(" {} ", title.into()), bold(color)))
        .padding(Padding::horizontal(1))
}

fn spinner(now: Timestamp) -> &'static str {
    const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    FRAMES[(now.as_millisecond() / 100).rem_euclid(10) as usize]
}

/// The slice of a list to draw, scrolled so the cursor stays visible and
/// centred once the list is longer than the space it has.
pub fn viewport(total: usize, cursor: usize, capacity: usize) -> (usize, usize) {
    if total == 0 {
        return (0, 0);
    }
    let size = capacity.clamp(1, total);
    let start = cursor.saturating_sub(size / 2).min(total - size);
    (start, start + size)
}

fn status_style(status: Status) -> (&'static str, Color) {
    match status {
        Status::Valid => ("●", Color::Green),
        // Grey, not yellow: with the login still good, expired credentials are
        // the resting state of any session nobody keeps, and one key from
        // fixed. Yellow is kept for the states that need a human.
        Status::Expired => ("○", Color::DarkGray),
        Status::NeedsLogin | Status::NeedsCode => ("▲", Color::Yellow),
        Status::Error => ("✗", Color::Red),
    }
}

/// Line glyphs, not blocks: full-height blocks touch from one row to the next
/// and a column of bars turns into one slab. Heavy against light also tells
/// the two halves apart where the colours do not.
const BAR_FILLED: &str = "━";
const BAR_EMPTY: &str = "─";

/// The filled and empty halves of a lifetime bar, and its colour.
pub fn life_bar(
    expires_at: Option<Timestamp>,
    now: Timestamp,
    lead: SignedDuration,
) -> (String, String, Color) {
    let remaining = expires_at
        .map(|at| at - now)
        .filter(|left| *left > SignedDuration::ZERO);
    let Some(remaining) = remaining else {
        return (String::new(), BAR_EMPTY.repeat(BAR_WIDTH), Color::DarkGray);
    };
    let fraction = (remaining.as_secs() as f64 / BAR_FULL_SECONDS as f64).clamp(0.0, 1.0);
    let filled = ((fraction * BAR_WIDTH as f64).ceil() as usize).clamp(1, BAR_WIDTH);
    let color = if remaining <= lead {
        Color::Yellow
    } else {
        Color::Green
    };
    (
        BAR_FILLED.repeat(filled),
        BAR_EMPTY.repeat(BAR_WIDTH - filled),
        color,
    )
}

const MARKER_WIDTH: usize = 1;
const STATUS_WIDTH: usize = 14;
const LEFT_WIDTH: usize = 8;
const SCOPE_WIDTH: usize = 13;
const COLUMN_GAP: usize = 2;
const MIN_NAME_WIDTH: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListLayout {
    pub name: usize,
    pub bar: bool,
    pub scope: bool,
}

/// Which columns fit, and how wide the name gets.
///
/// The name is as wide as the longest one needs, within reason. When that
/// does not fit, columns go least-important-first — the account, then the
/// lifetime bar — before a single character of a name is clipped: the name is
/// what tells sessions apart.
pub fn list_layout(inner_width: usize, longest_name: usize, allow_scope: bool) -> ListLayout {
    let wanted = longest_name.clamp(MIN_NAME_WIDTH, MAX_NAME_WIDTH);
    let needed = |name: usize, bar: bool, scope: bool| {
        let columns = 3 + usize::from(bar) + usize::from(scope);
        MARKER_WIDTH
            + name
            + STATUS_WIDTH
            + LEFT_WIDTH
            + if bar { BAR_WIDTH } else { 0 }
            + if scope { SCOPE_WIDTH } else { 0 }
            + COLUMN_GAP * columns
    };
    for (bar, scope) in [(true, allow_scope), (true, false), (false, false)] {
        if needed(wanted, bar, scope) <= inner_width {
            return ListLayout {
                name: wanted,
                bar,
                scope,
            };
        }
    }
    let name = inner_width
        .saturating_sub(needed(0, false, false))
        .max(MIN_NAME_WIDTH)
        .min(wanted);
    ListLayout {
        name,
        bar: false,
        scope: false,
    }
}

pub fn draw(frame: &mut Frame, model: &Model) {
    let [header, body, status, hints] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area().inner(ratatui::layout::Margin::new(1, 0)));

    draw_header(frame, header, model);
    frame.render_widget(Paragraph::new(status_line(model)), status);
    frame.render_widget(Paragraph::new(hint_line(model, hints.width)), hints);

    if !model.loaded {
        let line = Line::from(vec![
            Span::styled(spinner(model.now), bold(ACCENT)),
            Span::raw(" Reading your sessions…"),
        ]);
        frame.render_widget(Paragraph::new(line), body);
    } else if let Some(login) = &model.login {
        draw_login(frame, body, login, model.now);
    } else if let Some(code) = &model.code {
        draw_code(frame, body, code, model.now);
    } else if let Some(add) = &model.add {
        draw_add(frame, body, add, model.now);
    } else {
        match model.screen {
            Screen::Help => draw_help(frame, body),
            Screen::Settings { cursor } => draw_settings(frame, body, model, cursor),
            Screen::Details => draw_details(frame, body, model),
            Screen::List if model.wide => {
                let [list, details] =
                    Layout::horizontal([Constraint::Min(40), Constraint::Length(DETAILS_WIDTH)])
                        .areas(body);
                draw_list(frame, list, model);
                draw_details(frame, details, model);
            }
            Screen::List => draw_list(frame, body, model),
        }
    }
}

fn draw_header(frame: &mut Frame, area: Rect, model: &Model) {
    let brand = Line::from(vec![
        Span::styled("stayin", bold(BRAND)),
        Span::styled(concat!("  v", env!("CARGO_PKG_VERSION")), dim()),
    ]);
    frame.render_widget(Paragraph::new(brand), area);

    if model.sessions.is_empty() {
        return;
    }
    let total = model.sessions.len();
    let kept = model.sessions.iter().filter(|s| s.kept).count();
    let attention = model
        .sessions
        .iter()
        .filter(|s| s.status.needs_attention())
        .count();
    let mut summary = vec![Span::styled(
        format!(
            "{total} session{} · {kept} kept alive",
            if total == 1 { "" } else { "s" }
        ),
        dim(),
    )];
    if attention > 0 {
        summary.push(Span::styled(
            format!(" · {attention} need attention"),
            Style::new().fg(Color::Yellow),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(summary)).alignment(Alignment::Right),
        area,
    );
}

/// One reserved row: the filter, a message, or where the cursor is. It never
/// changes height, so nothing appearing in it can make the layout jump.
fn status_line(model: &Model) -> Line<'static> {
    let listing = model.login.is_none()
        && model.code.is_none()
        && model.add.is_none()
        && model.screen == Screen::List;
    if listing && (model.filtering || !model.filter.is_empty()) {
        let tail = if model.filtering {
            "▏  Enter apply · Esc clear".to_string()
        } else {
            format!(
                "  — {}/{} shown · Esc clears",
                model.visible().len(),
                model.sessions.len()
            )
        };
        return Line::from(vec![
            Span::styled(format!("/{}", model.filter), Style::new().fg(ACCENT)),
            Span::styled(tail, dim()),
        ]);
    }
    if let Some(toast) = &model.toast {
        let color = match toast.tone {
            Tone::Info => ACCENT,
            Tone::Success => Color::Green,
            Tone::Error => Color::Red,
        };
        return Line::from(Span::styled(toast.text.clone(), Style::new().fg(color)));
    }
    if listing && model.loaded {
        return Line::from(Span::styled(cursor_hint(model), dim()));
    }
    Line::default()
}

/// One line of advice about the session under the cursor.
///
/// "expired" reads like a dead end when one key fixes it without a browser,
/// and with nothing kept the open dashboard renews nothing at all — which
/// nothing else on screen says. A valid session says whether it is kept and
/// what that buys, so the marker and the space key explain themselves.
pub fn cursor_hint(model: &Model) -> String {
    let visible = model.visible();
    let Some(current) = visible.get(model.cursor) else {
        return String::new();
    };
    let position = format!("{}/{}", model.cursor + 1, visible.len());
    let advice = match current.status {
        Status::Expired if current.kept => "renews by itself in a moment · r does it now",
        Status::Expired => "r refreshes it, no login needed · space keeps it alive",
        Status::NeedsLogin => "r signs in",
        Status::NeedsCode => "r asks for your MFA code",
        Status::Error => "r tries again",
        Status::Valid if current.kept => {
            return format!(
                "{position}  —  {KEPT_MARKER} kept alive · renews itself {} min before it expires",
                model.settings.lead_minutes
            );
        }
        Status::Valid if !model.sessions.iter().any(|s| s.kept) => {
            "nothing is kept alive yet · space keeps this one fresh"
        }
        Status::Valid => "not kept alive, it will expire · space keeps it alive",
    };
    if advice.is_empty() {
        position
    } else {
        format!("{position}  —  {advice}")
    }
}

/// The list legend in display order: what acts on the session, then the app.
/// The number ranks each key: when the legend would not fit, the highest go
/// first, one at a time, because a legend clipped mid-word hides the one key
/// that explains the rest. `?` goes last for that reason, and `q` before the
/// keys nobody could guess.
const LIST_KEYS: [(&str, &str, u8); 10] = [
    ("↑↓", "move", 9),
    ("r", "refresh", 2),
    ("space", "keep alive", 1),
    ("c", "copy", 5),
    ("o", "console", 6),
    ("n", "new", 7),
    ("/", "filter", 4),
    ("s", "settings", 8),
    ("?", "help", 0),
    ("q", "quit", 3),
];
const KEY_GAP: usize = 2;

fn list_keys(width: usize) -> Vec<(&'static str, &'static str)> {
    let mut keys = LIST_KEYS.to_vec();
    let plain = |keys: &[(&'static str, &'static str, u8)]| -> Vec<(&'static str, &'static str)> {
        keys.iter().map(|(key, label, _)| (*key, *label)).collect()
    };
    while keys.len() > 1 && keys_width(&plain(&keys)) > width {
        let last = keys.iter().map(|(_, _, rank)| *rank).max().unwrap_or(0);
        keys.retain(|(_, _, rank)| *rank != last);
    }
    plain(&keys)
}

fn keys_width(keys: &[(&str, &str)]) -> usize {
    keys.iter()
        .map(|(key, label)| key.chars().count() + 1 + label.chars().count() + KEY_GAP)
        .sum::<usize>()
        .saturating_sub(KEY_GAP)
}

fn hint_line(model: &Model, width: u16) -> Line<'static> {
    let keys: Vec<(&str, &str)> = if let Some(login) = &model.login {
        match (&login.error, &login.prompt) {
            (Some(_), _) | (_, None) => vec![("Esc", "cancel")],
            _ => vec![
                ("Enter", "open browser"),
                ("c", "copy URL"),
                ("Esc", "cancel"),
            ],
        }
    } else if model.code.is_some() {
        vec![("Enter", "submit"), ("Esc", "cancel")]
    } else if let Some(add) = &model.add {
        match add {
            AddView::Loading => vec![("Esc", "cancel")],
            AddView::Failed(_) => vec![("any key", "back")],
            AddView::Choose { .. } => vec![
                ("↑↓", "move"),
                ("Enter", "select"),
                ("type", "filter"),
                ("Esc", "back"),
            ],
            AddView::Input { .. } => vec![("Enter", "save"), ("Esc", "back")],
        }
    } else {
        match model.screen {
            Screen::Help => vec![("any key", "back")],
            Screen::Settings { cursor: 0 } => {
                vec![("↑↓", "move"), ("space", "toggle"), ("Esc", "back")]
            }
            Screen::Settings { .. } => vec![("↑↓", "move"), ("←→", "adjust"), ("Esc", "back")],
            Screen::Details => vec![
                ("r", "refresh"),
                ("space", "keep alive"),
                ("c", "copy env"),
                ("o", "console"),
                ("Esc", "back"),
            ],
            Screen::List => list_keys(usize::from(width)),
        }
    };
    let mut spans = Vec::new();
    for (key, label) in keys {
        spans.push(Span::styled(key.to_string(), bold(ACCENT)));
        spans.push(Span::styled(
            format!(" {label}{}", " ".repeat(KEY_GAP)),
            dim(),
        ));
    }
    Line::from(spans)
}

// ── The list ─────────────────────────────────────────────────────────────────

fn draw_list(frame: &mut Frame, area: Rect, model: &Model) {
    let visible = model.visible();
    let block = panel("Sessions", Color::DarkGray);

    if visible.is_empty() {
        let text = if model.filter.is_empty() {
            vec![
                Line::from("No sessions yet."),
                Line::default(),
                Line::from(Span::styled(
                    "stayin reads the profiles in ~/.aws/config.",
                    dim(),
                )),
                Line::from(Span::styled(
                    "Press n to add one from your SSO portal.",
                    dim(),
                )),
            ]
        } else {
            vec![Line::from(Span::styled(
                format!("no session matches “{}”", model.filter),
                dim(),
            ))]
        };
        frame.render_widget(Paragraph::new(text).block(block), area);
        return;
    }

    let longest = visible
        .iter()
        .map(|s| s.id.name.chars().count())
        .max()
        .unwrap_or(0);
    // Beside the list, the details already show the account.
    let layout = list_layout(
        usize::from(area.width.saturating_sub(4)),
        longest,
        !model.wide,
    );
    let (show_bar, show_scope) = (layout.bar, layout.scope);
    let lead = SignedDuration::from_mins(i64::from(model.settings.lead_minutes));
    let capacity = usize::from(area.height.saturating_sub(3));
    let (start, end) = viewport(visible.len(), model.cursor, capacity);

    let rows = visible[start..end]
        .iter()
        .enumerate()
        .map(|(offset, session)| {
            let selected = start + offset == model.cursor;
            let busy = model.busy.contains(&session.id);
            let (glyph, color) = status_style(session.status);
            let status = if busy {
                Cell::from(Span::styled(
                    format!("{} refreshing", spinner(model.now)),
                    Style::new().fg(ACCENT),
                ))
            } else {
                Cell::from(Span::styled(
                    format!("{glyph} {}", session.status.label()),
                    Style::new().fg(color),
                ))
            };

            let left = time_left(session.expires_at, model.now);
            let left_color = match left.as_str() {
                "expired" | "—" => Color::DarkGray,
                _ => Color::Reset,
            };
            let mut cells = vec![
                Cell::from(Span::styled(
                    if session.kept { KEPT_MARKER } else { "" },
                    Style::new().fg(ACCENT),
                )),
                Cell::from(session.id.name.clone()),
                status,
            ];
            if show_bar {
                let (filled, empty, bar_color) = life_bar(session.expires_at, model.now, lead);
                cells.push(Cell::from(Line::from(vec![
                    Span::styled(filled, Style::new().fg(bar_color)),
                    Span::styled(empty, dim()),
                ])));
            }
            cells.push(Cell::from(Span::styled(left, Style::new().fg(left_color))));
            if show_scope {
                cells.push(Cell::from(Span::styled(
                    session.scope.clone().unwrap_or_default(),
                    dim(),
                )));
            }
            let row = Row::new(cells);
            if selected {
                row.style(
                    Style::new()
                        .bg(Color::Rgb(40, 44, 52))
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                row
            }
        });

    let mut widths = vec![
        Constraint::Length(MARKER_WIDTH as u16),
        Constraint::Length(layout.name as u16),
        Constraint::Length(STATUS_WIDTH as u16),
    ];
    let mut header = vec!["", "SESSION", "STATUS"];
    if show_bar {
        // The bar and the time beside it are one reading, under one header.
        widths.push(Constraint::Length(BAR_WIDTH as u16));
        header.push("LEFT");
    }
    widths.push(Constraint::Length(LEFT_WIDTH as u16));
    header.push(if show_bar { "" } else { "LEFT" });
    if show_scope {
        widths.push(Constraint::Length(SCOPE_WIDTH as u16));
        header.push("ACCOUNT");
    }

    let more = scroll_marker(start, visible.len() - end);
    let table = Table::new(rows, widths)
        .header(Row::new(header).style(dim().add_modifier(Modifier::BOLD)))
        .column_spacing(COLUMN_GAP as u16)
        .block(block.title_bottom(Span::styled(more, dim())));
    frame.render_widget(table, area);
}

/// What is off-screen above and below, naming only the sides that have something.
pub fn scroll_marker(above: usize, below: usize) -> String {
    let mut parts = Vec::new();
    if above > 0 {
        parts.push(format!("↑ {above}"));
    }
    if below > 0 {
        parts.push(format!("↓ {below}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" {} ", parts.join("  "))
    }
}

// ── Details ──────────────────────────────────────────────────────────────────

fn field(label: &str, value: Vec<Span<'static>>) -> Line<'static> {
    let mut spans = vec![Span::styled(format!("{label:<10}"), dim())];
    spans.extend(value);
    Line::from(spans)
}

fn with_clock(at: Timestamp, now: Timestamp) -> Vec<Span<'static>> {
    vec![
        Span::raw(time_left(Some(at), now)),
        Span::styled(format!("  ({})", clock(at)), dim()),
    ]
}

fn draw_details(frame: &mut Frame, area: Rect, model: &Model) {
    let Some(session) = model.current() else {
        frame.render_widget(panel("Details", Color::DarkGray), area);
        return;
    };
    let lines = detail_lines(session, model.now);
    let paragraph = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .block(panel(session.id.name.clone(), Color::DarkGray));
    frame.render_widget(paragraph, area);
}

fn detail_lines(session: &Session, now: Timestamp) -> Vec<Line<'static>> {
    let (glyph, color) = status_style(session.status);
    let mut lines = vec![field(
        "status",
        vec![
            Span::styled(
                format!("{glyph} {}", session.status.label()),
                Style::new().fg(color),
            ),
            Span::styled(
                if session.kept {
                    format!("  {KEPT_MARKER} kept alive")
                } else {
                    String::new()
                },
                Style::new().fg(ACCENT),
            ),
        ],
    )];

    // Strictly the credentials' own clock: a session that has never been
    // refreshed says so instead of echoing the login's expiry.
    lines.push(field(
        "expires",
        match session.expires_at {
            Some(at) => with_clock(at, now),
            None => vec![Span::styled("no credentials yet", dim())],
        },
    ));

    // Distinct from the row above: credentials last about an hour, a login
    // many hours — this is when a browser is next needed.
    match session.login {
        Login::NotNeeded => {}
        Login::Renewable => lines.push(field(
            "login",
            vec![Span::styled("renews without a browser", dim())],
        )),
        Login::Until(at) => lines.push(field("login", with_clock(at, now))),
        Login::Required => lines.push(field(
            "login",
            vec![Span::styled("required", Style::new().fg(Color::Yellow))],
        )),
    }

    lines.push(field("kind", vec![Span::raw(session.kind)]));
    for fact in &session.facts {
        let style = match fact.tone {
            session::Tone::Plain => Style::new(),
            session::Tone::Warning => Style::new().fg(Color::Yellow),
            session::Tone::Link => Style::new().fg(ACCENT).add_modifier(Modifier::UNDERLINED),
        };
        lines.push(field(
            fact.label,
            vec![Span::styled(fact.value.clone(), style)],
        ));
    }
    if let Some(error) = &session.error {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!("✗ {error}"),
            Style::new().fg(Color::Red),
        )));
    }

    // The two lines people come to a credential tool for, ready to copy.
    let name = &session.id.name;
    lines.push(Line::default());
    lines.push(Line::from(Span::styled("use it", dim())));
    lines.push(Line::from(format!("stayin use {name}")));
    lines.push(Line::from(format!("stayin run {name} -- <command>")));
    lines.push(Line::from(format!("eval \"$(stayin env {name})\"")));
    lines
}

// ── Overlays ─────────────────────────────────────────────────────────────────

fn draw_login(frame: &mut Frame, area: Rect, login: &LoginView, now: Timestamp) {
    let mut lines = Vec::new();
    match (&login.error, &login.prompt) {
        (Some(error), _) => {
            lines.push(Line::from(Span::styled(
                format!("✗ {error}"),
                Style::new().fg(Color::Red),
            )));
            lines.push(Line::from(Span::styled(
                "Check your network connection and the portal URL in ~/.aws/config.",
                dim(),
            )));
        }
        (None, None) => {
            lines.push(Line::from(vec![
                Span::styled(spinner(now), bold(ACCENT)),
                Span::raw(" Requesting a device code…"),
            ]));
        }
        (None, Some(prompt)) => {
            // The code comes first: it is the thing to check against the
            // browser, and it is short enough to never wrap.
            lines.push(field(
                "code",
                vec![Span::styled(prompt.code.clone(), bold(Color::Magenta))],
            ));
            lines.push(Line::default());
            lines.push(Line::from(Span::styled("url", dim())));
            lines.push(Line::from(Span::styled(
                prompt.url.clone(),
                Style::new().fg(ACCENT).add_modifier(Modifier::UNDERLINED),
            )));
            lines.push(Line::default());
            if prompt.expires_at <= now {
                lines.push(Line::from(Span::styled(
                    "✗ This code has expired — press Esc and try again.",
                    Style::new().fg(Color::Red),
                )));
            } else {
                lines.push(Line::from(vec![
                    Span::styled(spinner(now), bold(ACCENT)),
                    Span::raw(" Waiting for you to approve it in the browser…"),
                ]));
                lines.push(Line::from(Span::styled(
                    format!(
                        "  the code expires in {}",
                        countdown(prompt.expires_at, now)
                    ),
                    dim(),
                )));
            }
        }
    }
    let block = panel(format!("Sign in — {}", login.request.label), Color::Yellow);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
}

fn draw_code(frame: &mut Frame, area: Rect, code: &CodeView, now: Timestamp) {
    let digits: String = (0..6)
        .map(|i| code.input.chars().nth(i).unwrap_or('·'))
        .flat_map(|c| [c, ' '])
        .collect();
    let mut lines = vec![field(
        "code",
        vec![Span::styled(digits, bold(Color::Magenta))],
    )];
    if let Some(hint) = &code.request.hint {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(hint.clone(), dim())));
    }
    lines.push(Line::default());
    lines.push(if code.submitting {
        Line::from(vec![
            Span::styled(spinner(now), bold(ACCENT)),
            Span::raw(" Checking the code…"),
        ])
    } else if let Some(error) = &code.error {
        Line::from(Span::styled(
            format!("✗ {error}"),
            Style::new().fg(Color::Red),
        ))
    } else {
        Line::from(Span::styled(
            "Enter the current code from your authenticator.",
            dim(),
        ))
    });
    let block = panel(
        format!("MFA code — {}", code.request.session),
        Color::Yellow,
    );
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
}

fn draw_add(frame: &mut Frame, area: Rect, add: &AddView, now: Timestamp) {
    match add {
        AddView::Loading => {
            let line = Line::from(vec![
                Span::styled(spinner(now), bold(ACCENT)),
                Span::raw(" Asking your SSO portal…"),
            ]);
            frame.render_widget(
                Paragraph::new(line).block(panel("Add a session", Color::DarkGray)),
                area,
            );
        }
        AddView::Failed(message) => {
            let line = Line::from(Span::styled(
                format!("✗ {message}"),
                Style::new().fg(Color::Red),
            ));
            frame.render_widget(
                Paragraph::new(line)
                    .wrap(Wrap { trim: false })
                    .block(panel("Add a session", Color::Red)),
                area,
            );
        }
        AddView::Choose {
            title,
            choices,
            cursor,
            filter,
        } => {
            let matching: Vec<_> = choices
                .iter()
                .filter(|c| choice_matches(c, filter))
                .collect();
            let capacity = usize::from(area.height.saturating_sub(2));
            let (start, end) = viewport(matching.len(), *cursor, capacity);
            let rows = matching[start..end]
                .iter()
                .enumerate()
                .map(|(offset, choice)| {
                    let selected = start + offset == *cursor;
                    let style = if selected { bold(ACCENT) } else { Style::new() };
                    Row::new(vec![
                        Cell::from(Span::styled(if selected { "▸" } else { "" }, style)),
                        Cell::from(Span::styled(choice.label.clone(), style)),
                        Cell::from(Span::styled(choice.hint.clone().unwrap_or_default(), dim())),
                    ])
                });
            let footer = if filter.is_empty() {
                format!(" {} to choose from · type to filter ", choices.len())
            } else {
                format!(" /{filter} — {}/{} ", matching.len(), choices.len())
            };
            let block =
                panel(title.clone(), Color::DarkGray).title_bottom(Span::styled(footer, dim()));
            let widths = [
                Constraint::Length(1),
                Constraint::Min(10),
                Constraint::Length(16),
            ];
            if matching.is_empty() {
                let line = Line::from(Span::styled(format!("nothing matches “{filter}”"), dim()));
                frame.render_widget(Paragraph::new(line).block(block), area);
            } else {
                frame.render_widget(
                    Table::new(rows, widths).column_spacing(1).block(block),
                    area,
                );
            }
        }
        AddView::Input {
            title,
            value,
            summary,
            problem,
        } => {
            let mut lines = vec![field(
                "name",
                vec![Span::styled(format!("{value}▏"), bold(ACCENT))],
            )];
            for (label, text) in summary {
                lines.push(field(label, vec![Span::raw(text.clone())]));
            }
            lines.push(Line::default());
            lines.push(match problem {
                Err(error) => Line::from(Span::styled(
                    format!("✗ {error}"),
                    Style::new().fg(Color::Red),
                )),
                Ok(Some(warning)) => Line::from(Span::styled(
                    format!("▲ {warning}"),
                    Style::new().fg(Color::Yellow),
                )),
                Ok(None) => Line::from(Span::styled("written to ~/.aws/config", dim())),
            });
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(panel(title.clone(), Color::DarkGray)),
                area,
            );
        }
    }
}

// ── Help and settings ────────────────────────────────────────────────────────

fn draw_help(frame: &mut Frame, area: Rect) {
    let keys = [
        ("↑ ↓  k j", "move the cursor"),
        ("PgUp PgDn", "move a page"),
        ("g G  Home End", "jump to the first / last session"),
        (
            "Enter  → l",
            "open details (when they are not already beside the list)",
        ),
        ("/", "filter by name (Esc clears)"),
        ("r", "refresh now — signs in or asks for a code if needed"),
        (
            "space",
            "keep the session alive while stayin runs: renewed before it expires",
        ),
        ("c", "copy export lines to the clipboard"),
        ("y", "copy the session name"),
        ("o", "open the web console in a browser"),
        ("n", "add a session from your SSO portal"),
        ("s", "settings"),
        (
            "Esc  q",
            "close a screen; q on the list quits, Ctrl+C quits anywhere",
        ),
    ];
    let mut lines: Vec<Line> = keys
        .iter()
        .map(|(key, label)| {
            Line::from(vec![
                Span::styled(format!("{key:<15}"), bold(ACCENT)),
                Span::raw(*label),
            ])
        })
        .collect();
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        "Without the dashboard: stayin service install keeps sessions alive in the background.",
        dim(),
    )));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(panel("Keys", ACCENT)),
        area,
    );
}

fn draw_settings(frame: &mut Frame, area: Rect, model: &Model, cursor: usize) {
    let rows = [
        (
            "Desktop notifications",
            if model.settings.notifications {
                "on"
            } else {
                "off"
            }
            .to_string(),
            "notify when a kept session needs a login".to_string(),
        ),
        (
            "Renew ahead",
            format!("{} min", model.settings.lead_minutes),
            format!(
                "renew credentials this long before they expire ({LEAD_MINUTES_MIN}–{LEAD_MINUTES_MAX} min)"
            ),
        ),
    ];
    let mut lines = Vec::new();
    for (index, (label, value, _)) in rows.iter().enumerate() {
        let selected = index == cursor;
        let style = if selected { bold(ACCENT) } else { Style::new() };
        lines.push(Line::from(vec![
            Span::styled(if selected { "▸ " } else { "  " }, style),
            Span::styled(format!("{label:<24}"), style),
            Span::styled(value.clone(), style),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        rows[cursor.min(rows.len() - 1)].2.clone(),
        dim(),
    )));
    lines.push(Line::from(Span::styled(
        "changes are saved as you make them",
        dim(),
    )));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(panel("Settings", Color::DarkGray)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::provider::{Choice, CodeRequest, LoginPrompt, LoginRequest, Step};
    use crate::core::session::{Fact, SessionId};
    use crate::core::settings::Settings;
    use crate::tui::model::{Action, Msg, Outcome};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn now() -> Timestamp {
        "2026-06-11T12:00:00Z".parse().unwrap()
    }

    fn session(name: &str, status: Status, minutes: Option<i64>, kept: bool) -> Session {
        Session {
            id: SessionId::new("aws", name),
            kind: "sso",
            status,
            expires_at: minutes.map(|m| now() + SignedDuration::from_mins(m)),
            login: Login::Renewable,
            scope: Some("111111111111".into()),
            facts: vec![Fact::plain("role", "Developer")],
            error: None,
            kept,
        }
    }

    fn model(sessions: Vec<Session>) -> Model {
        let mut model = Model::new(Settings::default(), now());
        model.update(Msg::Sessions(sessions));
        model
    }

    fn three() -> Model {
        model(vec![
            session("dev", Status::Valid, Some(47), true),
            session("prod", Status::Expired, Some(-5), false),
            session("prod-admin", Status::NeedsLogin, None, false),
        ])
    }

    fn render(model: &Model, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, model)).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content
            .chunks(usize::from(width))
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(model: &mut Model, code: KeyCode) {
        model.update(Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    #[test]
    fn the_viewport_keeps_the_cursor_centred_and_clamps_at_the_ends() {
        assert_eq!(viewport(0, 0, 5), (0, 0));
        assert_eq!(viewport(3, 2, 5), (0, 3));
        assert_eq!(viewport(20, 0, 5), (0, 5));
        assert_eq!(viewport(20, 10, 5), (8, 13));
        assert_eq!(viewport(20, 19, 5), (15, 20));
        assert_eq!(viewport(20, 3, 0), (3, 4));
    }

    #[test]
    fn the_lifetime_bar_fills_with_time_left_and_warns_inside_the_lead() {
        let lead = SignedDuration::from_mins(5);
        let bar = |minutes: i64| {
            life_bar(
                Some(now() + SignedDuration::from_mins(minutes)),
                now(),
                lead,
            )
        };
        assert_eq!(
            bar(120),
            ("━━━━━━━━".to_string(), String::new(), Color::Green)
        );
        assert_eq!(
            bar(30),
            ("━━━━".to_string(), "────".to_string(), Color::Green)
        );
        assert_eq!(
            bar(3),
            ("━".to_string(), "───────".to_string(), Color::Yellow)
        );
        assert_eq!(bar(-1).0, "");
        assert_eq!(life_bar(None, now(), lead).1, "────────");
    }

    #[test]
    fn the_scroll_marker_names_only_the_sides_with_rows_off_screen() {
        assert_eq!(scroll_marker(0, 0), "");
        assert_eq!(scroll_marker(0, 2), " ↓ 2 ");
        assert_eq!(scroll_marker(3, 0), " ↑ 3 ");
        assert_eq!(scroll_marker(3, 2), " ↑ 3  ↓ 2 ");
    }

    #[test]
    fn columns_are_dropped_before_a_name_is_clipped() {
        let all = ListLayout {
            name: 18,
            bar: true,
            scope: true,
        };
        assert_eq!(list_layout(90, 18, true), all);
        // Short names still get a readable column; long ones are capped.
        assert_eq!(list_layout(90, 3, true).name, 10);
        assert_eq!(list_layout(200, 80, true).name, 42);
        // Beside the details pane the account is never shown.
        assert_eq!(
            list_layout(90, 18, false),
            ListLayout {
                name: 18,
                bar: true,
                scope: false
            }
        );
        // Narrowing: the account goes first, then the bar, then the name gives way.
        assert_eq!(
            list_layout(66, 18, true),
            ListLayout {
                name: 18,
                bar: true,
                scope: false
            }
        );
        assert_eq!(
            list_layout(50, 18, true),
            ListLayout {
                name: 18,
                bar: false,
                scope: false
            }
        );
        assert_eq!(
            list_layout(40, 18, true),
            ListLayout {
                name: 11,
                bar: false,
                scope: false
            }
        );
        assert_eq!(
            list_layout(5, 18, true),
            ListLayout {
                name: 10,
                bar: false,
                scope: false
            }
        );
    }

    #[test]
    fn the_list_shows_every_session_with_its_state_and_a_summary() {
        let screen = render(&three(), 90, 16);
        assert!(
            screen.contains("3 sessions · 1 kept alive · 1 need attention"),
            "{screen}"
        );
        assert!(screen.contains("⟳  dev         ● valid"), "{screen}");
        assert!(screen.contains("prod-admin  ▲ needs-login"), "{screen}");
        assert!(screen.contains("● valid"));
        assert!(screen.contains("47m"));
        assert!(screen.contains("○ expired"));
        assert!(screen.contains("▲ needs-login"));
        assert!(screen.contains("111111111111"));
        assert!(screen.contains("1/3"));
        assert!(
            screen.contains("o console  n new  / filter  ? help  q quit"),
            "{screen}"
        );
    }

    #[test]
    fn a_narrow_terminal_drops_columns_instead_of_breaking() {
        let screen = render(&three(), 44, 12);
        assert!(screen.contains("prod-admin"), "{screen}");
        assert!(screen.contains("needs-login"));
        assert!(!screen.contains("111111111111"));
        assert!(!screen.contains('━'));
        // The legend folds to what fits rather than being cut mid-word.
        assert!(
            screen.contains("r refresh  space keep alive  ? help"),
            "{screen}"
        );
    }

    #[test]
    fn a_wide_terminal_shows_details_beside_the_list() {
        let mut model = three();
        model.update(Msg::Resized { wide: true });
        let screen = render(&model, 120, 20);
        assert!(screen.contains("Sessions"));
        assert!(screen.contains("renews without a browser"), "{screen}");
        assert!(screen.contains("stayin run dev -- <command>"));
        // The details carry the account here, leaving the list room for names.
        assert!(!screen.contains("ACCOUNT"), "{screen}");
        assert!(screen.contains("role      Developer"));
    }

    #[test]
    fn the_hint_under_the_list_follows_the_cursor() {
        let mut model = three();
        assert!(cursor_hint(&model).contains("renews itself 5 min before it expires"));
        press(&mut model, KeyCode::Down);
        assert!(cursor_hint(&model).contains("no login needed"));
        press(&mut model, KeyCode::Down);
        assert!(cursor_hint(&model).contains("r signs in"));

        let nothing_kept = self::model(vec![session("dev", Status::Valid, Some(47), false)]);
        assert!(cursor_hint(&nothing_kept).contains("nothing is kept alive yet"));

        let one_kept = self::model(vec![
            session("dev", Status::Valid, Some(47), false),
            session("prod", Status::Valid, Some(47), true),
        ]);
        assert!(cursor_hint(&one_kept).contains("it will expire · space keeps it alive"));
    }

    #[test]
    fn the_legend_drops_whole_keys_as_the_terminal_narrows() {
        let labels = |width| {
            list_keys(width)
                .iter()
                .map(|(key, _)| *key)
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(labels(200), "↑↓ r space c o n / s ? q");
        assert_eq!(labels(88), "r space c o n / ? q");
        assert_eq!(labels(61), "r space c / ? q");
        assert_eq!(labels(42), "r space ?");
        assert_eq!(labels(3), "?");
    }

    #[test]
    fn an_empty_config_says_what_to_do_next() {
        let screen = render(&model(Vec::new()), 80, 12);
        assert!(screen.contains("No sessions yet."));
        assert!(screen.contains("Press n to add one"));
    }

    #[test]
    fn the_filter_is_shown_while_typing_and_after() {
        let mut model = three();
        press(&mut model, KeyCode::Char('/'));
        press(&mut model, KeyCode::Char('p'));
        assert!(render(&model, 90, 14).contains("/p▏  Enter apply"));
        press(&mut model, KeyCode::Enter);
        assert!(render(&model, 90, 14).contains("/p  — 2/3 shown"));
        press(&mut model, KeyCode::Char('/'));
        press(&mut model, KeyCode::Char('z'));
        assert!(render(&model, 90, 14).contains("no session matches “pz”"));
    }

    #[test]
    fn a_login_shows_the_code_the_url_and_how_long_is_left() {
        let mut model = three();
        press(&mut model, KeyCode::Char('r'));
        model.update(Msg::ActDone {
            id: SessionId::new("aws", "dev"),
            action: Action::Refresh,
            allow_login: true,
            outcome: Outcome::NeedsLogin(LoginRequest {
                key: "k".into(),
                label: "dev".into(),
            }),
        });
        assert!(render(&model, 90, 16).contains("Requesting a device code"));

        let prompt = LoginPrompt {
            url: "https://device.sso.eu-west-1.amazonaws.com/?user_code=ABCD-EFGH".into(),
            code: "ABCD-EFGH".into(),
            expires_at: now() + SignedDuration::from_secs(582),
        };
        model.update(Msg::LoginStarted {
            generation: 1,
            result: Ok(prompt),
        });
        let screen = render(&model, 90, 16);
        assert!(screen.contains("Sign in — dev"), "{screen}");
        assert!(screen.contains("code      ABCD-EFGH"));
        assert!(screen.contains("user_code=ABCD-EFGH"));
        assert!(screen.contains("the code expires in 9m 42s"));
        assert!(screen.contains("Enter open browser  c copy URL  Esc cancel"));

        model.update(Msg::Tick(now() + SignedDuration::from_secs(600)));
        assert!(render(&model, 90, 16).contains("This code has expired"));
    }

    #[test]
    fn the_code_prompt_shows_what_was_typed_and_a_rejection() {
        let mut model = three();
        let request = CodeRequest {
            session: "prod-admin".into(),
            hint: Some("arn:aws:iam::3:mfa/me".into()),
        };
        let needs_code = || Msg::ActDone {
            id: SessionId::new("aws", "dev"),
            action: Action::Refresh,
            allow_login: true,
            outcome: Outcome::NeedsCode(request.clone()),
        };
        press(&mut model, KeyCode::Char('r'));
        model.update(needs_code());
        press(&mut model, KeyCode::Char('1'));
        press(&mut model, KeyCode::Char('2'));
        let screen = render(&model, 90, 14);
        assert!(screen.contains("MFA code — prod-admin"), "{screen}");
        assert!(screen.contains("1 2 · · · ·"));
        assert!(screen.contains("arn:aws:iam::3:mfa/me"));

        press(&mut model, KeyCode::Enter);
        assert!(render(&model, 90, 14).contains("Checking the code"));
        model.update(needs_code());
        assert!(render(&model, 90, 14).contains("✗ that code was not accepted"));
    }

    #[test]
    fn the_add_wizard_draws_each_kind_of_step() {
        let mut model = three();
        press(&mut model, KeyCode::Char('n'));
        assert!(render(&model, 90, 14).contains("Asking your SSO portal"));

        let choices = vec![
            Choice {
                value: "1".into(),
                label: "Acme Dev".into(),
                hint: Some("111111111111".into()),
            },
            Choice {
                value: "2".into(),
                label: "Acme Prod".into(),
                hint: Some("222222222222".into()),
            },
        ];
        model.update(Msg::AddStep {
            provider: "aws".into(),
            step: Step::Choose {
                title: "Choose an account".into(),
                choices,
            },
        });
        let screen = render(&model, 90, 14);
        assert!(screen.contains("Choose an account"), "{screen}");
        assert!(screen.contains("▸ Acme Dev"));
        assert!(screen.contains("222222222222"));
        assert!(screen.contains("2 to choose from"));

        press(&mut model, KeyCode::Char('z'));
        assert!(render(&model, 90, 14).contains("nothing matches “z”"));

        model.update(Msg::AddStep {
            provider: "aws".into(),
            step: Step::Input {
                title: "Name it".into(),
                default: "acme-prod-admin".into(),
                summary: vec![("role".into(), "Admin".into())],
            },
        });
        model.update(Msg::AddChecked(Ok(Some(
            "acme-prod-admin already exists — Enter overwrites it".into(),
        ))));
        let screen = render(&model, 90, 14);
        assert!(screen.contains("name      acme-prod-admin▏"), "{screen}");
        assert!(screen.contains("role      Admin"));
        assert!(screen.contains("▲ acme-prod-admin already exists"));
    }

    #[test]
    fn help_and_settings_render() {
        let mut model = three();
        press(&mut model, KeyCode::Char('?'));
        assert!(render(&model, 90, 20).contains("keep the session alive while stayin runs"));
        press(&mut model, KeyCode::Char('x'));
        press(&mut model, KeyCode::Char('s'));
        let screen = render(&model, 90, 14);
        assert!(screen.contains("▸ Desktop notifications   on"), "{screen}");
        assert!(screen.contains("Renew ahead"));
        assert!(screen.contains("5 min"));
    }

    #[test]
    fn nothing_panics_in_a_tiny_terminal() {
        let mut model = three();
        for (width, height) in [(1, 1), (10, 3), (20, 5), (30, 8)] {
            render(&model, width, height);
        }
        model.update(Msg::Resized { wide: true });
        render(&model, 30, 6);
    }
}
