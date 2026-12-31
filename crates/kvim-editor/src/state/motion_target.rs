//! The cursor target of one motion command.

use std::num::NonZeroU32;

use kvim_core::TextRead;
use kvim_input::Command;

use super::{CommandContext, EditingState, MotionResult, repeat_count, target_line};
use crate::motion;
use crate::window::WindowState;

impl EditingState {
    pub(super) fn motion_target(
        &self,
        context: &CommandContext<'_>,
        window: &WindowState,
        command: Command,
        count: Option<NonZeroU32>,
    ) -> TextRead<MotionResult> {
        let buffer = context.buffer;
        let limit = self.column_limit();
        let repeat = repeat_count(count);
        let cursor = window.cursor;

        let moved = match command {
            Command::MoveLeft => motion::move_left(buffer, cursor, limit, repeat),
            Command::MoveRight => motion::move_right(buffer, cursor, limit, repeat),
            Command::MoveDown => motion::move_down(buffer, cursor, limit, repeat),
            Command::MoveUp => motion::move_up(buffer, cursor, limit, repeat),
            Command::MoveNextWordStart => {
                motion::move_next_word_start(buffer, cursor, limit, repeat)
            }
            Command::MovePreviousWordStart => {
                motion::move_previous_word_start(buffer, cursor, limit, repeat)
            }
            Command::MoveNextWordEnd => motion::move_next_word_end(buffer, cursor, limit, repeat),
            Command::MoveFirstColumn => motion::move_first_column(buffer, cursor, limit),
            Command::MoveFirstNonBlank => motion::move_first_non_blank(buffer, cursor, limit),
            Command::MoveLastNonBlank => motion::move_last_non_blank(buffer, cursor, limit, repeat),
            Command::MoveLineEnd => motion::move_line_end(buffer, cursor, limit, repeat),
            Command::MoveMatchingBracket => {
                let Some(found) = motion::move_matching_bracket(buffer, cursor, limit, repeat)?
                else {
                    return Ok(MotionResult::Missed);
                };
                Ok(found)
            }
            // A count before `gg` or `G` names a line, not a number of steps.
            Command::MoveFirstLine => motion::move_to_line(buffer, limit, target_line(count, 0)),
            Command::MoveLastLine => {
                let last = buffer.line_count() - 1;
                motion::move_to_line(buffer, limit, target_line(count, last))
            }
            Command::MoveHalfPageDown => {
                let rows = window.viewport.half_page_rows().saturating_mul(repeat);
                motion::move_down(buffer, cursor, limit, rows)
            }
            Command::MoveHalfPageUp => {
                let rows = window.viewport.half_page_rows().saturating_mul(repeat);
                motion::move_up(buffer, cursor, limit, rows)
            }
            Command::MoveFullPageDown => {
                let rows = window.viewport.full_page_rows().saturating_mul(repeat);
                motion::move_down(buffer, cursor, limit, rows)
            }
            Command::MoveFullPageUp => {
                let rows = window.viewport.full_page_rows().saturating_mul(repeat);
                motion::move_up(buffer, cursor, limit, rows)
            }
            Command::SearchNext | Command::SearchPrevious => {
                let Some(query) = context.search else {
                    return Ok(MotionResult::Missed);
                };
                let direction = if command == Command::SearchPrevious {
                    query.direction().reversed()
                } else {
                    query.direction()
                };
                let Some(found) = self.repeat_search(context, window, query, direction, repeat)?
                else {
                    return Ok(MotionResult::Missed);
                };
                Ok(found)
            }
            _ => return Ok(MotionResult::NotAMotion),
        }?;
        Ok(MotionResult::Moved(moved))
    }
}
