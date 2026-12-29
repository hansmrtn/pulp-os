pub const HEADER_Y: u16 = 12;
pub const HEADER_H: u16 = 52;
pub const BACK: [u16; 4] = [0, 8, 72, 60];
pub const LIST_TOP: u16 = 80;
pub const LIST_BOTTOM: u16 = 752;

pub fn contains([left, top, width, height]: [u16; 4], x: u16, y: u16) -> bool {
    x >= left && x < left + width && y >= top && y < top + height
}

pub fn row_height(font_height: u16) -> u16 {
    (font_height.saturating_add(36).max(64) + 7) & !7
}

pub fn single_row_height(font_height: u16) -> u16 {
    (font_height.saturating_add(22).max(56) + 7) & !7
}

pub fn list_capacity(row_height: u16) -> usize {
    ((LIST_BOTTOM - LIST_TOP) / row_height.max(1)) as usize
}

pub fn list_row(index: usize, height: u16) -> [u16; 4] {
    [16, LIST_TOP + index as u16 * height, 448, height]
}

pub fn list_hit(x: u16, y: u16, height: u16, count: usize) -> Option<usize> {
    if !(16..464).contains(&x) || !(LIST_TOP..LIST_BOTTOM).contains(&y) {
        return None;
    }
    let row = ((y - LIST_TOP) / height.max(1)) as usize;
    (row < count.min(list_capacity(height))).then_some(row)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderTap {
    Previous,
    Next,
    ReadingControls,
    None,
}

pub fn reader_tap(x: u16, y: u16) -> ReaderTap {
    if x >= 480 || !(40..760).contains(&y) {
        ReaderTap::None
    } else if x < 160 {
        ReaderTap::Previous
    } else if x >= 320 {
        ReaderTap::Next
    } else {
        ReaderTap::ReadingControls
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_hit_targets_match_rows_and_leave_the_home_edge_free() {
        for font_height in [22, 26, 31, 37, 47] {
            let height = row_height(font_height);
            let count = list_capacity(height);
            for i in 0..count {
                let [x, y, w, h] = list_row(i, height);
                assert_eq!(list_hit(x + w / 2, y + h / 2, height, count), Some(i));
                assert!(y + h <= LIST_BOTTOM);
            }
            assert_eq!(list_hit(240, 760, height, count), None);
            assert_eq!(list_hit(240, LIST_TOP + height, height, 1), None);
        }
    }

    #[test]
    fn reading_taps_do_not_turn_pages_from_reserved_gesture_edges() {
        assert_eq!(reader_tap(80, 400), ReaderTap::Previous);
        assert_eq!(reader_tap(400, 400), ReaderTap::Next);
        assert_eq!(reader_tap(240, 400), ReaderTap::ReadingControls);
        assert_eq!(reader_tap(80, 20), ReaderTap::None);
        assert_eq!(reader_tap(400, 790), ReaderTap::None);
    }
}
