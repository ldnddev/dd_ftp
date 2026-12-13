//! Caret placement from measured glyph boundaries.
//!
//! `bounds[i]` is the x position of the boundary before character `i`.
//! The last entry is the end of the text. A click uses those positions,
//! never a fixed width per character.

/// Character index for a click `x` pixels into the measured text.
pub fn caret_at(bounds: &[f32], x: f32) -> usize {
    if bounds.len() <= 1 {
        return 0;
    }
    let last = bounds.len() - 1;
    if x <= bounds[0] {
        return 0;
    }
    if x >= bounds[last] {
        return last;
    }
    for index in 0..last {
        let mid = (bounds[index] + bounds[index + 1]) * 0.5;
        if x < mid {
            return index;
        }
    }
    last
}

/// One boundary per character, plus the end. `x_at` takes a byte offset.
pub fn char_bounds(text: &str, x_at: impl Fn(usize) -> f32) -> Vec<f32> {
    let mut bounds = Vec::with_capacity(text.chars().count() + 1);
    bounds.push(x_at(0));
    let mut byte = 0;
    for ch in text.chars() {
        byte += ch.len_utf8();
        bounds.push(x_at(byte));
    }
    bounds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_glyph_is_not_seven_pixels() {
        // 'b' is 30px wide. A click 12px in is still on 'a'/'b' boundary area,
        // which a 7px estimate would call character 1 (12/7 rounds to 2).
        let bounds = [0.0, 10.0, 40.0, 50.0];
        assert_eq!(caret_at(&bounds, 12.0), 1);
        assert_eq!(caret_at(&bounds, 3.0), 0);
        assert_eq!(caret_at(&bounds, 30.0), 2);
        assert_eq!(caret_at(&bounds, 55.0), 3);
        assert_eq!(caret_at(&[], 12.0), 0);
    }

    #[test]
    fn char_bounds_follow_byte_offsets() {
        let text = "aβc";
        let bounds = char_bounds(text, |byte| byte as f32 * 2.0);
        assert_eq!(bounds, vec![0.0, 2.0, 6.0, 8.0]);
        assert_eq!(caret_at(&bounds, 3.0), 1);
    }
}
