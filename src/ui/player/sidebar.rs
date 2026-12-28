//! Persistent current-track column beside every browsing page.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Borders};

use crate::app::{App, MouseAction};
use crate::ui::mouse::{MouseMap, MouseTarget};
use crate::ui::palette::ambient;
use crate::ui::split::light;
use crate::ui::text::display_width;
use crate::ui::{Split, Splits, shell};

fn default_width(area: Rect) -> u16 {
    let width = area.width;
    let limit = if width < 72 { width.div_ceil(3) } else { width.div_ceil(2) };
    // What it keeps free at the edge must not cost the queue its artists.
    let edge = if width >= 120 { shell::margin(width) } else { 0 };
    (width * 2 / 5).clamp(28, 48).min(limit) + edge
}

pub(in crate::ui) fn needs_compact_layout(area: Rect) -> bool {
    let content = Rect { width: area.width - default_width(area), ..area };
    shell::inset(content).width < 64
}

/// Calculate how much room the sidebar would take if shown.
pub(in crate::ui) fn areas(area: Rect, has_track: bool, splits: &Splits) -> (Rect, Option<Rect>) {
    if !has_track || area.is_empty() {
        return (area, None);
    }
    let default = default_width(area);
    let width = if area.width >= 40 {
        splits.size(Split::SidebarWidth, area.width)
            .map_or(default, |width| width.clamp(14, area.width - 24))
    } else { default };
    let [content, sidebar] = Layout::horizontal([
        Constraint::Min(0), Constraint::Length(width),
    ]).areas(area);
    (content, Some(sidebar))
}

/// Render identity and tabs, returning the cover box for the shared image pass.
pub(in crate::ui) fn render(frame: &mut Frame, app: &mut App, area: Rect, main: Rect, mouse: &mut MouseMap) -> Option<Rect> {
    let now = app.now.as_ref()?;
    let accent = ambient(app);
    // A free column parts it from the page.
    let column = Rect { x: area.x + 1, width: area.width.saturating_sub(1 + shell::margin(main.width)), ..area };
    let framed = shell::has_frame(area);
    let line = Style::default().fg(shell::EDGE);
    let block = Block::new().borders(if framed { Borders::ALL } else { Borders::LEFT })
        .border_type(BorderType::Rounded).border_style(line);
    let rows = block.inner(column);
    frame.render_widget(block, column);
    let inner = Rect { y: rows.y, height: rows.height, ..shell::panel_inset(column) };

    // One line parts what is playing from the panels, and carries their tabs.
    let gap = u16::from(inner.height >= 12);
    // Free rows above and below the heading, and one more above the title.
    let spare = u16::from(inner.height >= 30);
    let taken = spare + 1 + gap + (3 + spare) + gap + 2;
    let max = inner.height.saturating_sub(taken + 5);
    // The pointer drags the line, which is below the rows it resizes.
    let bounds = Rect { y: inner.y + taken - 1, height: inner.height.saturating_sub(taken), ..inner };
    // In a lower window the panels need the rows of the frame back from the cover.
    let default = (inner.height / 3).saturating_sub(1 - spare);
    let height = app.splits.size(Split::SidebarArtwork, bounds.height).unwrap_or(default).clamp(max.min(2), max);
    let [_, header, _, art, info, _, panel] = Layout::vertical([
        Constraint::Length(spare), Constraint::Length(1), Constraint::Length(gap), Constraint::Length(height),
        Constraint::Length(3 + spare), Constraint::Length(gap), Constraint::Min(0),
    ]).areas(inner);
    // In line with the names of the tabs.
    let [header, art, info] = [header, art, info].map(|area| Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area });
    const HEADING: &str = "NOW PLAYING";
    let room = usize::from(header.width).saturating_sub(HEADING.len() + 1);
    let button = ["Open player →", "Open →"].into_iter().find(|label| display_width(label) <= room).unwrap_or("→");
    let [heading, expand] = Layout::horizontal([
        Constraint::Min(0), Constraint::Length(display_width(button) as u16),
    ]).areas(header);
    frame.render_widget(Line::styled(HEADING, Style::default().fg(accent).add_modifier(Modifier::BOLD)), heading);
    frame.render_widget(Line::styled(button, Style::default().fg(accent)), expand);
    mouse.targets.push(MouseTarget::Area(expand, MouseAction::OpenPlayer));
    super::render_track_info(frame, now, app.snapshot(), info, accent);
    super::register_identity_targets(mouse, now, super::track_info_rows(info)[2]);
    if app.cover.is_none() && !art.is_empty() {
        super::message(frame, "Artwork loading…", art);
    }

    mouse.targets.push(MouseTarget::PlayerPanel(Rect { y: panel.y, height: panel.height, ..column }, now.tab));
    let divider = Rect { y: panel.y + 1, height: panel.height.saturating_sub(1).min(1), ..panel };
    if framed {
        let across = format!("├{}┤", "─".repeat(usize::from(column.width).saturating_sub(2)));
        frame.render_widget(Line::styled(across, line), Rect { y: divider.y, height: divider.height, ..column });
    }
    // Keyboard shortcuts still belong to the browsing page. Sidebar tabs are
    // mouse controls until the expanded player is opened.
    let hidden = mouse.key_hints_hidden;
    mouse.key_hints_hidden = true;
    // As much room below the list as above it.
    let below = u16::from(panel.height >= 12);
    super::render_panel(frame, app, Rect { height: panel.height - below, ..panel }, mouse);
    mouse.key_hints_hidden = hidden;

    if max > 2 && !divider.is_empty() {
        if app.splits.active == Some(Split::SidebarArtwork) {
            // All the way to the sides of the frame.
            light(frame, if framed { Rect { x: column.x + 1, width: column.width - 2, ..divider } } else { divider });
        }
        mouse.targets.push(MouseTarget::Divider(divider, Split::SidebarArtwork, bounds));
    }
    if main.width >= 40 {
        if app.splits.active == Some(Split::SidebarWidth) { light(frame, Rect { width: 1, ..column }); }
        // The free columns beside the edge count too, as one is a small target.
        mouse.targets.push(MouseTarget::Divider(Rect { width: 3, ..area }, Split::SidebarWidth, main));
    }
    (!art.is_empty()).then_some(art)
}
