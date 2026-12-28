//! Expanded player: selectable detail panels above independently scrolling lyrics.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Tab};
use crate::ui::mouse::{MouseMap, MouseTarget};
use crate::ui::palette::{ambient, tab_mark};
use crate::ui::split::{TAB_MARK, light};
use crate::ui::{Split, shell};

use super::lyrics::render_lyrics;

/// Names the lower region like an open tab. The upper one is named by its tabs.
const HEADING: &str = " Lyrics ";

pub(super) fn render(frame: &mut Frame, app: &mut App, area: Rect, mouse: &mut MouseMap) {
    let Some(now) = app.now.as_ref() else { return; };
    if now.tab == Tab::Lyrics && now.lyrics_expanded {
        super::render_panel(frame, app, area, mouse);
        return;
    }
    let tab = if now.tab == Tab::Lyrics { now.detail_tab } else { now.tab };
    // Short windows retain both regions with fewer rows in each.
    let details_height = if area.height >= 12 {
        app.splits.size(Split::PlayerDetails, area.height)
            .unwrap_or(area.height * 2 / 5 + u16::from(area.height >= 20))
            .clamp(6, area.height - 6)
    } else { (area.height * 2 / 5).max(6).min(area.height.saturating_sub(1)) };
    let [details, lyrics] = Layout::vertical([
        Constraint::Length(details_height),
        Constraint::Min(0),
    ]).areas(area);
    super::render_tabbed_panel(frame, app, details, mouse, tab,
        &[Tab::UpNext, Tab::Related, Tab::Comments]);
    let gap = u16::from(area.height >= 14);
    let [_, top, line, _, content] = Layout::vertical([
        Constraint::Length(gap), Constraint::Length(1), Constraint::Length(1),
        Constraint::Length(u16::from(lyrics.height >= 12)), Constraint::Min(0),
    ]).areas(lyrics);
    let accent = ambient(app);
    let mark = usize::from(line.width).min(HEADING.len());
    let [heading, _, controls] = Layout::horizontal([
        Constraint::Length(HEADING.len() as u16), Constraint::Length(1), Constraint::Min(0),
    ]).areas(top);
    frame.render_widget(Line::styled(HEADING,
        Style::default().fg(Color::White).add_modifier(Modifier::BOLD)), heading);
    frame.render_widget(Line::from(vec![
        Span::styled(TAB_MARK.repeat(mark), Style::default().fg(tab_mark(accent))),
        Span::styled("─".repeat(usize::from(line.width) - mark), Style::default().fg(shell::EDGE)),
    ]), line);
    if area.height > 12 && !line.is_empty() {
        if app.splits.active == Some(Split::PlayerDetails) { light(frame, line); }
        // The pointer drags the line, which is below the region it resizes.
        let bounds = Rect { y: area.y + gap + 1, ..area };
        mouse.targets.push(MouseTarget::Divider(line, Split::PlayerDetails, bounds));
    }
    let snap = app.snapshot();
    let Some(now) = app.now.as_ref() else { return; };
    mouse.targets.push(MouseTarget::PlayerPanel(lyrics, Tab::Lyrics));
    if !controls.is_empty() {
        super::render_lyrics_controls(frame, now, controls, accent, mouse);
    }
    if content.is_empty() { return; }
    let (total, following) = render_lyrics(frame, now, &snap, content, content.height >= 12);
    app.clamp_panel(Tab::Lyrics, content.height as usize, total, following);
}
