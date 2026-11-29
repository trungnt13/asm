//! Optional presentation groups over unchanged history cells.
//! Each group opens to the original previews, not full tool output.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Weak;

use crate::history_cell::ToolCallSummary;
use crate::history_cell::UnifiedExecInteractionCell;
use crate::line_truncation::truncate_line_with_ellipsis_if_overflow;
use crate::thread_transcript::is_hidden_activity_detail;

use super::*;

#[derive(Default)]
pub(super) struct CollapsedToolGroups {
    enabled: bool,
    max_lines: usize,
    summaries: RefCell<HashMap<EntryKey, CachedToolSummary>>,
    layouts: HashMap<(usize, usize, usize), Arc<TextLayout>>,
}

struct CachedToolSummary {
    source: Weak<dyn HistoryCell>,
    summary: Option<ToolCallSummary>,
}

impl CollapsedToolGroups {
    pub(super) fn invalidate_layouts(&mut self) {
        self.summaries
            .get_mut()
            .retain(|_, entry| entry.source.strong_count() > 0);
        self.layouts.clear();
    }

    fn summary(&self, cell: &Arc<dyn HistoryCell>) -> Option<ToolCallSummary> {
        if !cell.has_stable_transcript_height() {
            return cell.tool_call_summary();
        }
        self.summaries
            .borrow_mut()
            .entry(EntryKey::cell(cell))
            .or_insert_with(|| CachedToolSummary {
                source: Arc::downgrade(cell),
                summary: cell.tool_call_summary(),
            })
            .summary
            .clone()
    }
}

impl TranscriptView {
    pub(crate) fn set_collapse_tool_calls(&mut self, enabled: bool, max_lines: usize) {
        if self.collapsed_tools.enabled != enabled || self.collapsed_tools.max_lines != max_lines {
            self.collapsed_tools.enabled = enabled;
            self.collapsed_tools.max_lines = max_lines;
            self.collapsed_tools.invalidate_layouts();
            self.cache.clear();
            self.live_key = None;
        }
    }

    pub(super) fn collapse_tool_calls_enabled(&self) -> bool {
        self.collapsed_tools.enabled
    }

    pub(super) fn groups_tools(&self) -> bool {
        self.collapsed_tools.enabled && !self.detailed && self.mode == HistoryRenderMode::Rich
    }

    fn pinned_tool_group(&self, cells: &[Arc<dyn HistoryCell>], index: usize) -> bool {
        cells.get(index).is_some_and(|cell| {
            self.snapshot()
                .and_then(|snapshot| snapshot.pinned.get(&EntryKey::cell(cell)))
                .is_some_and(|layout| layout.disclosure && layout.row_count() > 0)
        })
    }

    fn is_tool_group_member(&self, cells: &[Arc<dyn HistoryCell>], index: usize) -> bool {
        self.groups_tools()
            && cells
                .get(index)
                .is_some_and(|cell| self.collapsed_tools.summary(cell).is_some())
    }

    fn previous_tool_group_member(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
    ) -> Option<usize> {
        if self.pinned_tool_group(cells, index) {
            return None;
        }
        cells[..index]
            .iter()
            .rposition(|cell| !is_hidden_tool_group_detail(cell))
            .filter(|&previous| self.collapsed_tools.summary(&cells[previous]).is_some())
    }

    pub(super) fn tool_group_start(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
    ) -> Option<usize> {
        if !self.is_tool_group_member(cells, index) {
            return None;
        }
        let mut start = index;
        while let Some(previous) = self.previous_tool_group_member(cells, start) {
            start = previous;
        }
        Some(start)
    }

    fn tool_group_members<'a>(
        &self,
        cells: &'a [Arc<dyn HistoryCell>],
        start: usize,
    ) -> &'a [Arc<dyn HistoryCell>] {
        let len = cells[start..]
            .iter()
            .enumerate()
            .take_while(|(offset, cell)| {
                (*offset == 0 || !self.pinned_tool_group(cells, start + offset))
                    && (is_hidden_tool_group_detail(cell)
                        || self.collapsed_tools.summary(cell).is_some())
            })
            .count();
        &cells[start..start + len]
    }

    pub(super) fn tool_group_ids(
        &self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
    ) -> Option<Vec<String>> {
        if !self.is_tool_group_member(cells, index) {
            return None;
        }
        if self.previous_tool_group_member(cells, index).is_some() {
            return Some(Vec::new());
        }
        Some(
            self.tool_group_members(cells, index)
                .iter()
                .flat_map(|cell| cell.activity_ids())
                .collect(),
        )
    }

    pub(super) fn tool_group_layout(
        &mut self,
        cells: &[Arc<dyn HistoryCell>],
        index: usize,
    ) -> Option<Arc<TextLayout>> {
        if !self.is_tool_group_member(cells, index) {
            return None;
        }
        let width = self.area.width.max(/*other*/ 1);
        // Followers stay in canonical history for full transcripts, search, and pagination.
        if self.previous_tool_group_member(cells, index).is_some() {
            return Some(Arc::new(TextLayout::new(Vec::new(), width)));
        }
        let key = (cells.as_ptr() as usize, cells.len(), index);
        if let Some(layout) = self.collapsed_tools.layouts.get(&key) {
            return Some(Arc::clone(layout));
        }
        let members = self.tool_group_members(cells, index);
        let ids = members
            .iter()
            .flat_map(|cell| cell.activity_ids())
            .collect::<Vec<_>>();
        let expanded = self.disclosure.is_expanded(&ids);
        if expanded {
            self.disclosure.expanded.extend(ids);
        }
        let mut summary = ToolCallSummary::default();
        let mut counted = HashSet::new();
        for cell in members {
            if let Some(member) = self.collapsed_tools.summary(cell) {
                if member.count_key.is_none_or(|key| counted.insert(key)) {
                    summary.count += member.count;
                    summary.agent_starts += member.agent_starts;
                    summary.agent_completions += member.agent_completions;
                }
                summary.running |= member.running;
                for name in member.names {
                    if !summary.names.contains(&name) {
                        summary.names.push(name);
                    }
                }
            }
        }
        let mut lines = summary_lines(&summary, width, expanded, self.collapsed_tools.max_lines);
        if expanded {
            for cell in members {
                lines.extend(cell.compact_hyperlink_lines(width));
            }
        }
        let mut layout = TextLayout::new(lines, width);
        // The summary is itself the focus target; avoid an extra "Show details" row.
        layout.disclosure = true;
        if index > 0 {
            layout = layout.with_leading_separator();
        }
        let layout = Arc::new(layout);
        self.collapsed_tools
            .layouts
            .insert(key, Arc::clone(&layout));
        Some(layout)
    }
}

fn is_hidden_tool_group_detail(cell: &Arc<dyn HistoryCell>) -> bool {
    is_hidden_activity_detail(cell)
        || cell
            .as_any()
            .downcast_ref::<UnifiedExecInteractionCell>()
            .is_some_and(UnifiedExecInteractionCell::is_poll)
}

pub(crate) fn summary_lines(
    summary: &ToolCallSummary,
    width: u16,
    expanded: bool,
    max_lines: usize,
) -> Vec<HyperlinkLine> {
    let marker = if expanded { "▾" } else { "▸" };
    let verb = if summary.running { "Running" } else { "Ran" };
    let noun = if summary.count == 1 {
        "tool call"
    } else {
        "tool calls"
    };
    let mut counts = Vec::new();
    if summary.count > 0 {
        counts.push(format!("{verb} {} {noun}", summary.count));
    }
    if summary.agent_starts > 0 {
        let agents = if summary.agent_starts == 1 {
            "agent"
        } else {
            "agents"
        };
        counts.push(format!("{} {agents} started", summary.agent_starts));
    }
    if summary.agent_completions > 0 {
        counts.push(format!("{} completed", summary.agent_completions));
    }
    let header = format!("{marker} {}", counts.join(" · "));
    let max_lines = max_lines.max(/*other*/ 1);
    let mut visible = summary.names.len();
    let text = loop {
        let mut names = summary.names[..visible].join(", ");
        let omitted = summary.names.len() - visible;
        if omitted > 0 {
            if !names.is_empty() {
                names.push_str(", ");
            }
            names.push_str(&format!("+{omitted} more"));
        }
        let text = if names.is_empty() {
            header.clone()
        } else {
            format!("{header} ({names})")
        };
        let line = Line::from(text.clone());
        let fits = if max_lines == 1 {
            line.width() <= usize::from(width)
        } else {
            let rows = crate::wrapping::word_wrap_line(&line, width.max(/*other*/ 1) as usize);
            rows.len() <= max_lines
                && rows.iter().all(|row| {
                    crate::line_truncation::line_width(row) <= usize::from(width.max(/*other*/ 1))
                })
        };
        if fits || visible == 0 {
            break text;
        }
        visible -= 1;
    };
    if max_lines == 1 {
        return vec![
            truncate_line_with_ellipsis_if_overflow(Line::from(text).dim(), usize::from(width))
                .into(),
        ];
    }
    let mut lines =
        crate::wrapping::word_wrap_lines([Line::from(text).dim()], width.max(/*other*/ 1) as usize);
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            // Even the counts can exceed a very narrow budget; mark the clipped header.
            last.spans.push("…".into());
            *last = truncate_line_with_ellipsis_if_overflow(last.clone(), usize::from(width));
        }
    }
    lines.into_iter().map(HyperlinkLine::from).collect()
}

#[cfg(test)]
#[path = "tool_groups_tests.rs"]
pub(super) mod tests;

#[cfg(test)]
#[path = "tool_group_navigation_tests.rs"]
mod navigation_tests;
