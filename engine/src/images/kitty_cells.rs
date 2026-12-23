//! The cells of a picture in kitty's protocol: each holds a character that stands for one
//! part of it. The first cell of a row says which picture, row and column it shows; the
//! others say nothing and go on from the cell on their left. So where something else is
//! drawn over a picture (a popup, the mark on a video), the first cell to the right of it
//! has to say it too: the terminal leaves the rest of the row empty otherwise.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

const PLACEHOLDER: char = '\u{10EEEE}';

/// The marks that stand for the numbers from 0 to 296, in this order, from kitty's
/// `rowcolumn-diacritics.txt`.
const MARKS: &str = "\
    \u{305}\u{30D}\u{30E}\u{310}\u{312}\u{33D}\u{33E}\u{33F}\u{346}\u{34A}\u{34B}\u{34C}\
    \u{350}\u{351}\u{352}\u{357}\u{35B}\u{363}\u{364}\u{365}\u{366}\u{367}\u{368}\u{369}\
    \u{36A}\u{36B}\u{36C}\u{36D}\u{36E}\u{36F}\u{483}\u{484}\u{485}\u{486}\u{487}\u{592}\
    \u{593}\u{594}\u{595}\u{597}\u{598}\u{599}\u{59C}\u{59D}\u{59E}\u{59F}\u{5A0}\u{5A1}\
    \u{5A8}\u{5A9}\u{5AB}\u{5AC}\u{5AF}\u{5C4}\u{610}\u{611}\u{612}\u{613}\u{614}\u{615}\
    \u{616}\u{617}\u{657}\u{658}\u{659}\u{65A}\u{65B}\u{65D}\u{65E}\u{6D6}\u{6D7}\u{6D8}\
    \u{6D9}\u{6DA}\u{6DB}\u{6DC}\u{6DF}\u{6E0}\u{6E1}\u{6E2}\u{6E4}\u{6E7}\u{6E8}\u{6EB}\
    \u{6EC}\u{730}\u{732}\u{733}\u{735}\u{736}\u{73A}\u{73D}\u{73F}\u{740}\u{741}\u{743}\
    \u{745}\u{747}\u{749}\u{74A}\u{7EB}\u{7EC}\u{7ED}\u{7EE}\u{7EF}\u{7F0}\u{7F1}\u{7F3}\
    \u{816}\u{817}\u{818}\u{819}\u{81B}\u{81C}\u{81D}\u{81E}\u{81F}\u{820}\u{821}\u{822}\
    \u{823}\u{825}\u{826}\u{827}\u{829}\u{82A}\u{82B}\u{82C}\u{82D}\u{951}\u{953}\u{954}\
    \u{F82}\u{F83}\u{F86}\u{F87}\u{135D}\u{135E}\u{135F}\u{17DD}\u{193A}\u{1A17}\u{1A75}\
    \u{1A76}\u{1A77}\u{1A78}\u{1A79}\u{1A7A}\u{1A7B}\u{1A7C}\u{1B6B}\u{1B6D}\u{1B6E}\
    \u{1B6F}\u{1B70}\u{1B71}\u{1B72}\u{1B73}\u{1CD0}\u{1CD1}\u{1CD2}\u{1CDA}\u{1CDB}\
    \u{1CE0}\u{1DC0}\u{1DC1}\u{1DC3}\u{1DC4}\u{1DC5}\u{1DC6}\u{1DC7}\u{1DC8}\u{1DC9}\
    \u{1DCB}\u{1DCC}\u{1DD1}\u{1DD2}\u{1DD3}\u{1DD4}\u{1DD5}\u{1DD6}\u{1DD7}\u{1DD8}\
    \u{1DD9}\u{1DDA}\u{1DDB}\u{1DDC}\u{1DDD}\u{1DDE}\u{1DDF}\u{1DE0}\u{1DE1}\u{1DE2}\
    \u{1DE3}\u{1DE4}\u{1DE5}\u{1DE6}\u{1DFE}\u{20D0}\u{20D1}\u{20D4}\u{20D5}\u{20D6}\
    \u{20D7}\u{20DB}\u{20DC}\u{20E1}\u{20E7}\u{20E9}\u{20F0}\u{2CEF}\u{2CF0}\u{2CF1}\
    \u{2DE0}\u{2DE1}\u{2DE2}\u{2DE3}\u{2DE4}\u{2DE5}\u{2DE6}\u{2DE7}\u{2DE8}\u{2DE9}\
    \u{2DEA}\u{2DEB}\u{2DEC}\u{2DED}\u{2DEE}\u{2DEF}\u{2DF0}\u{2DF1}\u{2DF2}\u{2DF3}\
    \u{2DF4}\u{2DF5}\u{2DF6}\u{2DF7}\u{2DF8}\u{2DF9}\u{2DFA}\u{2DFB}\u{2DFC}\u{2DFD}\
    \u{2DFE}\u{2DFF}\u{A66F}\u{A67C}\u{A67D}\u{A6F0}\u{A6F1}\u{A8E0}\u{A8E1}\u{A8E2}\
    \u{A8E3}\u{A8E4}\u{A8E5}\u{A8E6}\u{A8E7}\u{A8E8}\u{A8E9}\u{A8EA}\u{A8EB}\u{A8EC}\
    \u{A8ED}\u{A8EE}\u{A8EF}\u{A8F0}\u{A8F1}\u{AAB0}\u{AAB2}\u{AAB3}\u{AAB7}\u{AAB8}\
    \u{AABE}\u{AABF}\u{AAC1}\u{FE20}\u{FE21}\u{FE22}\u{FE23}\u{FE24}\u{FE25}\u{FE26}\
    \u{10A0F}\u{10A38}\u{1D185}\u{1D186}\u{1D187}\u{1D188}\u{1D189}\u{1D1AA}\u{1D1AB}\
    \u{1D1AC}\u{1D1AD}\u{1D242}\u{1D243}\u{1D244}";

fn mark(number: usize) -> Option<char> {
    MARKS.chars().nth(number)
}

/// Where a picture was drawn in this frame.
#[derive(Clone, Copy)]
pub struct KittyCells {
    pub area: Rect,
    /// Rows of the picture scrolled out above `area`.
    pub skip: u16,
    /// The number that the terminal knows the picture by.
    pub id: u32,
}

impl KittyCells {
    /// Has the cells say what they show where the one on their left does not say it any
    /// more. For the finished frame: whatever is drawn over the picture is in `buffer`.
    pub fn name_parts(&self, buffer: &mut Buffer) {
        let [high, red, green, blue] = self.id.to_be_bytes();
        let color = Color::Rgb(red, green, blue);
        for (y, row) in (self.area.top()..self.area.bottom()).zip(usize::from(self.skip)..) {
            // The first cell of a row says it already.
            let mut left_says = true;
            for (x, column) in (self.area.left()..self.area.right()).zip(0..) {
                let Some(cell) = buffer.cell_mut((x, y)) else {
                    break;
                };
                let ours = cell.fg == color && cell.symbol().contains(PLACEHOLDER);
                if ours
                    && !left_says
                    && cell.symbol().chars().eq([PLACEHOLDER])
                    && let (Some(row), Some(column), Some(high)) =
                        (mark(row), mark(column), mark(usize::from(high)))
                {
                    let symbol: String = [PLACEHOLDER, row, column, high].iter().collect();
                    cell.set_symbol(&symbol);
                }
                left_says = ours;
            }
        }
    }
}

/// What a terminal shows in a cell: the picture's number, and the row and column of it.
#[cfg(test)]
pub(crate) fn shown_in(buffer: &Buffer, x: u16, y: u16) -> Option<(u32, usize, usize)> {
    let cell = buffer.cell((x, y))?;
    let (_, marks) = cell.symbol().split_once(PLACEHOLDER)?;
    let Color::Rgb(red, green, blue) = cell.fg else {
        return None;
    };
    let id = u32::from_be_bytes([0, red, green, blue]);
    let numbers: Vec<usize> = marks
        .chars()
        .map(|mark| {
            MARKS
                .chars()
                .position(|m| m == mark)
                .expect("one of the marks")
        })
        .collect();
    match numbers[..] {
        [row, column, high] => Some((id | (high as u32) << 24, row, column)),
        [] => {
            let left = x.checked_sub(1).and_then(|left| {
                let same = buffer.cell((left, y))?.fg == cell.fg;
                shown_in(buffer, left, y).filter(|_| same)
            });
            Some(left.map_or((id, 0, 0), |(id, row, column)| (id, row, column + 1)))
        }
        _ => panic!("a cell with {} marks", numbers.len()),
    }
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Size;
    use ratatui::widgets::Widget;
    use ratatui_image::protocol::kitty::Kitty;
    use ratatui_image::sliced::{SignedPosition, SlicedImage, SlicedProtocol};

    use super::*;

    const ID: u32 = 0x2A01_0203;

    /// A picture of `size` cells as the library draws it into `area`, without its first
    /// `skip` rows.
    fn drawn(size: (u16, u16), area: Rect, skip: u16) -> (Buffer, KittyCells) {
        let picture = crate::images::demo_picture(4, 4);
        let cells = Size::new(size.0, size.1);
        let kitty = Kitty::new(picture, cells, ID, false, false, false).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, area.right() + 2, area.bottom() + 1));
        let position = SignedPosition {
            x: 0,
            y: -(skip as i16),
        };
        SlicedImage::new(&SlicedProtocol::Kitty(kitty), position).render(area, &mut buffer);
        (buffer, KittyCells { area, skip, id: ID })
    }

    #[test]
    fn the_marks_are_the_ones_that_the_library_draws_with() {
        assert_eq!(MARKS.chars().count(), 297);
        let (buffer, _) = drawn((1, 297), Rect::new(0, 0, 1, 297), 0);
        for row in 0..297 {
            assert_eq!(shown_in(&buffer, 0, row), Some((ID, usize::from(row), 0)));
        }
    }

    #[test]
    fn a_picture_goes_on_to_the_right_of_what_is_drawn_over_it() {
        let area = Rect::new(3, 1, 12, 5);
        let (mut buffer, cells) = drawn((12, 7), area, 2);
        let untouched = buffer.clone();
        cells.name_parts(&mut buffer);
        assert_eq!(buffer, untouched, "nothing is drawn over it");

        // In the middle, over the left edge, and two with one cell between them.
        for (left, right, y) in [(6, 9, 1), (2, 5, 2), (5, 7, 4), (8, 10, 4)] {
            for x in left..right {
                buffer[(x, y)].reset();
            }
        }
        assert_ne!(shown_in(&buffer, 9, 1), Some((ID, 2, 6)));
        cells.name_parts(&mut buffer);
        let mut left = 0;
        for at in area.positions() {
            if let Some(shown) = shown_in(&buffer, at.x, at.y) {
                let part = (usize::from(at.y - 1 + 2), usize::from(at.x - 3));
                assert_eq!(shown, (ID, part.0, part.1), "at {at:?}");
                left += 1;
            }
        }
        assert_eq!(left, 60 - 3 - 2 - 2 - 2);
        // Only the cells that need it say it.
        let marked = |buffer: &Buffer| {
            let long = |cell: &&ratatui::buffer::Cell| cell.symbol().chars().count() > 1;
            buffer.content().iter().filter(long).count()
        };
        assert_eq!(marked(&buffer), marked(&untouched) - 1 + 4);
    }

    #[test]
    fn a_cell_of_another_picture_stays_as_it_is() {
        let area = Rect::new(0, 0, 6, 1);
        let (mut buffer, cells) = drawn((6, 1), area, 0);
        buffer[(2, 0)].set_fg(Color::Rgb(9, 9, 9));
        cells.name_parts(&mut buffer);
        assert_eq!(buffer[(2, 0)].symbol(), "\u{10EEEE}");
        assert_eq!(shown_in(&buffer, 3, 0), Some((ID, 0, 3)));
    }
}
