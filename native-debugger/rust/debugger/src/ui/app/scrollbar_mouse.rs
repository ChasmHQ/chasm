//! Mouse interaction with the vertical scrollbars: the panes', the Keys panel's and the
//! command palette's option list. The hit regions follow `ScrollBarRender.render_bar`:
//! track clicks page, the thumb captures the pointer, and movement uses
//! `grabbed_position + delta * virtual_size / window_size`.

use super::{App, PANE_ORDER, pane_index, pane_metrics, pane_spec};
use crate::ui::theme::Color;

/// A running selection auto-scroll: the pane and the lines each frame moves it.
#[derive(Clone, Copy)]
pub(super) struct AutoScroll {
    pane: usize,
    lines: f64,
}

/// `App.SELECT_AUTO_SCROLL_LINES` and `SELECT_AUTO_SCROLL_SPEED / MAX_FPS`.
const AUTO_SCROLL_LINES: i64 = 3;
const AUTO_SCROLL_SPEED: f64 = 60.0;
const FRAME_RATE: f64 = 60.0;

/// Which widget a scrollbar scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BarOwner {
    Pane(usize),
    Keys,
    Palette,
}

#[derive(Clone, Copy)]
pub(super) struct ScrollbarDrag {
    pub owner: BarOwner,
    origin_y: u16,
    position: f32,
}

#[derive(Clone, Copy)]
struct Bar {
    owner: BarOwner,
    y: u32,
    size: usize,
    virtual_size: usize,
    position: f32,
}

impl App {
    fn scrollbar_at(&self, x: u16, y: u16) -> Option<Bar> {
        let inside = |left: u32, width: u32, top: u32, height: usize| {
            u32::from(x) >= left && u32::from(x) < left + width && u32::from(y) >= top && u32::from(y) < top + height as u32
        };
        if let Some(palette) = &self.palette {
            // The modal palette screen takes every mouse event.
            let layout = palette.list_layout(self.width, self.height);
            let width = u32::from(self.width);
            if layout.scrollbar && width >= 2 && inside(width - 2, 2, 8, layout.max_lines) {
                return Some(Bar { owner: BarOwner::Palette, y: 8, size: layout.max_lines,
                    virtual_size: layout.total, position: palette.scrollbar });
            }
            return None;
        }
        let keys_width = self.keys_panel_width();
        if keys_width > 0 {
            let (lines, scrollbar) = self.keys_table();
            let column = u32::from(self.width) - keys_width + 2 + (keys_width - 3 - super::keys_panel::SCROLLBAR as u32);
            if scrollbar && inside(column, super::keys_panel::SCROLLBAR as u32, 0, usize::from(self.height)) {
                return Some(Bar { owner: BarOwner::Keys, y: 0, size: usize::from(self.height),
                    virtual_size: lines.len(), position: self.keys_scrollbar as f32 });
            }
        }
        if self.maximized {
            return None;
        }
        for id in PANE_ORDER.iter().rev() {
            let geom = pane_metrics(*id, self.pane_region(*id), self.show_lowlevel);
            let pane = self.pane(*id);
            if geom.content_width == 0 || geom.content_height == 0 || pane.virtual_height <= geom.content_height {
                continue;
            }
            if inside(geom.content_x + geom.content_width as u32 - 1, 1, geom.content_y, geom.content_height) {
                return Some(Bar { owner: BarOwner::Pane(pane_index(*id)), y: geom.content_y, size: geom.content_height,
                    virtual_size: pane.virtual_height, position: pane.scrollbar_position });
            }
        }
        None
    }

    /// `Screen._check_auto_scroll`: a drag in the top or bottom band of a scrollable pane
    /// scrolls it, faster the nearer the edge.
    pub(super) fn check_auto_scroll(&mut self, x: u16, y: u16, delta_y: i32) {
        if self.drag_anchor.is_none() {
            return;
        }
        if self.auto_scroll.is_none() && delta_y.abs() < 1 {
            // A horizontal move: the user does not want to scroll.
            return;
        }
        let (x, y) = (i64::from(x), i64::from(y));
        for id in PANE_ORDER.iter().rev() {
            let rect = self.pane_region(*id);
            if rect.width == 0 || rect.height == 0 {
                continue;
            }
            if x < i64::from(rect.x) || x >= i64::from(rect.x + rect.width) || y < i64::from(rect.y) || y >= i64::from(rect.y + rect.height) {
                continue;
            }
            let geom = pane_metrics(*id, rect, self.show_lowlevel);
            let index = pane_index(*id);
            let pane = &self.panes[index];
            if pane.virtual_height > geom.content_height && geom.content_height > 0 {
                let (left, width) = (i64::from(geom.content_x), geom.content_width as i64);
                let (top, height) = (i64::from(geom.content_y), geom.content_height as i64);
                if x >= left && x < left + width {
                    // `get_auto_scroll_regions`: each band stays inside its half.
                    let up_end = top + AUTO_SCROLL_LINES.min(height / 2);
                    let down_start = (top + height - AUTO_SCROLL_LINES).max(top + height / 2);
                    if y >= top && y < up_end {
                        if pane.scroll_y > 0.0 {
                            let speed = (AUTO_SCROLL_LINES - (y - top)) as f64 / AUTO_SCROLL_LINES as f64;
                            if speed != 0.0 {
                                self.start_auto_scroll(index, -1.0, speed);
                                return;
                            }
                        }
                    } else if y >= down_start && y < top + height && pane.scroll_y < pane.max_scroll_y() as f32 {
                        let speed = (y - down_start) as f64 / AUTO_SCROLL_LINES as f64;
                        if speed != 0.0 {
                            self.start_auto_scroll(index, 1.0, speed);
                            return;
                        }
                    }
                }
            }
            break;
        }
        self.auto_scroll = None;
    }

    /// `Screen._start_auto_scroll`: replace the timer and scroll once straight away.
    fn start_auto_scroll(&mut self, pane: usize, direction: f64, speed: f64) {
        self.auto_scroll = Some(AutoScroll { pane, lines: direction * (AUTO_SCROLL_SPEED / FRAME_RATE) * speed });
        self.auto_scroll_elapsed = std::time::Duration::ZERO;
        self.auto_scroll_tick();
    }

    /// One timer callback: scroll the pane. `_update_select` re-applies the select
    /// state, whose end was resolved at the last pointer move, so the highlight itself
    /// only changes on the next move.
    pub fn auto_scroll_tick(&mut self) {
        let Some(scroll) = self.auto_scroll else { return };
        if self.drag_anchor.is_none() {
            return;
        }
        let position = f64::from(self.panes[scroll.pane].scroll_y) + scroll.lines;
        self.pane_scrollbar_to(scroll.pane, position as f32);
    }

    /// Drive the 60 FPS timer from elapsed wall-clock time.
    pub fn advance_auto_scroll(&mut self, elapsed: std::time::Duration) {
        if self.auto_scroll.is_none() {
            return;
        }
        self.auto_scroll_elapsed += elapsed;
        let frame = std::time::Duration::from_secs_f64(1.0 / FRAME_RATE);
        while self.auto_scroll_elapsed >= frame && self.auto_scroll.is_some() {
            self.auto_scroll_elapsed -= frame;
            self.auto_scroll_tick();
        }
    }

    pub fn auto_scrolling(&self) -> bool {
        self.auto_scroll.is_some()
    }

    pub(super) fn scrollbar_down(&mut self, x: u16, y: u16) -> bool {
        self.mouse_pointer = Some((x, y));
        let Some(bar) = self.scrollbar_at(x, y) else { return false };
        self.scrollbar_pressed = true;
        self.drag_anchor = None;
        self.drag_pointer = None;
        let size = bar.size as f64;
        let virtual_size = bar.virtual_size as f64;
        let thumb_size = (size * size / virtual_size).max(1.0);
        let position = (size - thumb_size) * f64::from(bar.position) / (virtual_size - size);
        let start = (position * 8.0) as usize;
        let end = start + (thumb_size * 8.0).ceil() as usize;
        let row = (u32::from(y) - bar.y) as usize;
        let is_thumb = row >= start / 8 && (row < end / 8 || (row == end / 8 && end % 8 != 0));
        if is_thumb {
            self.scrollbar_drag = Some(ScrollbarDrag { owner: bar.owner, origin_y: y, position: bar.position });
        } else {
            // `scroll_page_up/down`: one window height.
            let delta = if row < start / 8 { -(bar.size as f32) } else { bar.size as f32 };
            let current = self.scroll_of(bar.owner);
            self.scrollbar_to(bar.owner, current + delta);
        }
        true
    }

    pub(super) fn scrollbar_move(&mut self, x: u16, y: u16) -> bool {
        self.mouse_pointer = Some((x, y));
        if let Some(grab) = self.scrollbar_drag {
            if let Some(bar) = self.bar_geometry(grab.owner) {
                let delta = i32::from(y) - i32::from(grab.origin_y);
                let position = grab.position + delta as f32 * bar.virtual_size as f32 / bar.size as f32;
                self.scrollbar_to(grab.owner, position);
            }
            return true;
        }
        self.scrollbar_pressed
    }

    pub(super) fn scrollbar_up(&mut self, x: u16, y: u16) -> bool {
        self.mouse_pointer = Some((x, y));
        if !self.scrollbar_pressed {
            return false;
        }
        self.scrollbar_pressed = false;
        self.scrollbar_drag = None;
        // Screen posts TextSelected even when the release belongs to a scrollbar.
        self.copy_selection();
        true
    }

    /// The visible size and the content size of a scrollbar's widget.
    fn bar_geometry(&self, owner: BarOwner) -> Option<Bar> {
        match owner {
            BarOwner::Pane(index) => {
                let id = PANE_ORDER[index];
                let geom = pane_metrics(id, self.pane_region(id), self.show_lowlevel);
                (geom.content_height > 0).then(|| Bar { owner, y: geom.content_y, size: geom.content_height,
                    virtual_size: self.panes[index].virtual_height, position: self.panes[index].scrollbar_position })
            }
            BarOwner::Keys => Some(Bar { owner, y: 0, size: usize::from(self.height).max(1),
                virtual_size: self.keys_table().0.len(), position: self.keys_scrollbar as f32 }),
            BarOwner::Palette => {
                let palette = self.palette.as_ref()?;
                let layout = palette.list_layout(self.width, self.height);
                Some(Bar { owner, y: 8, size: layout.max_lines, virtual_size: layout.total, position: palette.scrollbar })
            }
        }
    }

    fn scroll_of(&self, owner: BarOwner) -> f32 {
        match owner {
            BarOwner::Pane(index) => self.panes[index].scroll_y,
            BarOwner::Keys => self.keys_scroll as f32,
            BarOwner::Palette => self.palette.as_ref().map_or(0.0, |palette| palette.scroll),
        }
    }

    fn scrollbar_to(&mut self, owner: BarOwner, position: f32) {
        match owner {
            BarOwner::Pane(index) => self.pane_scrollbar_to(index, position),
            BarOwner::Keys => {
                // The help panel's scroll offsets are whole lines.
                let old = self.keys_scroll;
                self.keys_scroll = position.clamp(0.0, self.keys_max_scroll() as f32).round() as usize;
                self.sync_keys_scrollbar(old);
            }
            BarOwner::Palette => {
                let (width, height) = (self.width, self.height);
                if let Some(palette) = self.palette.as_mut() {
                    let layout = palette.list_layout(width, height);
                    palette.scroll_to(position, layout.total.saturating_sub(layout.max_lines) as f32, layout.scrollbar);
                }
            }
        }
    }

    pub(super) fn pane_scrollbar_to(&mut self, index: usize, position: f32) {
        let pane = &mut self.panes[index];
        let old = pane.scroll_y;
        pane.scroll_y = position.clamp(0.0, pane.max_scroll_y() as f32);
        pane.sync_scrollbar_position(old);
        // `ScrollBar.validate_position`: a granularity of 1/8 of a cell.
        pane.scrollbar_position = (pane.scrollbar_position * 8.0).trunc() / 8.0;
        if pane.scroll_y as i64 != old as i64 {
            let target = if PANE_ORDER[index] == crate::ui::layout::PaneId::Log { pane.max_scroll_y() } else { pane.anchor_target() };
            pane.user_scrolled = pane.scroll_y as usize != target;
        }
        pane.update_marker(pane_spec(PANE_ORDER[index]).anchor_hint);
    }

    /// The thumb colour: grabbed, hovered or at rest.
    pub(super) fn bar_color(&self, owner: BarOwner) -> Color {
        if self.scrollbar_drag.is_some_and(|grab| grab.owner == owner) {
            return self.theme.scrollbar_active;
        }
        if self.mouse_pointer.and_then(|(x, y)| self.scrollbar_at(x, y)).is_some_and(|bar| bar.owner == owner) {
            return self.theme.scrollbar_hover;
        }
        self.theme.scrollbar
    }

    pub(super) fn scrollbar_color(&self, index: usize) -> Color {
        self.bar_color(BarOwner::Pane(index))
    }
}
