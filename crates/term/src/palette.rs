pub const DEFAULT_FG: u32 = 0xe6e8eb;
pub const DEFAULT_BG: u32 = 0x0b0d10;

const ANSI: [u32; 16] = [
    0x0d1117, 0xf85149, 0x3fb950, 0xd29922, 0x58a6ff, 0xbc8cff, 0x39c5cf, 0xc9d1d9, 0x6e7681, 0xff7b72, 0x7ee787, 0xe3b341, 0x79c0ff,
    0xd2a8ff, 0x56d4dd, 0xf0f3f6,
];

const CUBE_LEVELS: [u32; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];

pub fn indexed(index: u8) -> u32 {
    match index {
        0..=15 => ANSI[usize::from(index)],
        16..=231 => {
            let offset = u32::from(index - 16);
            let red = CUBE_LEVELS[(offset / 36) as usize];
            let green = CUBE_LEVELS[((offset / 6) % 6) as usize];
            let blue = CUBE_LEVELS[(offset % 6) as usize];
            (red << 16) | (green << 8) | blue
        }
        232..=255 => {
            let level = 8 + 10 * u32::from(index - 232);
            (level << 16) | (level << 8) | level
        }
    }
}

pub fn rgb(red: u8, green: u8, blue: u8) -> u32 {
    (u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_range_uses_theme() {
        assert_eq!(indexed(1), 0xf85149);
        assert_eq!(indexed(15), 0xf0f3f6);
    }

    #[test]
    fn colour_cube_matches_xterm() {
        assert_eq!(indexed(16), 0x000000);
        assert_eq!(indexed(196), 0xff0000);
        assert_eq!(indexed(231), 0xffffff);
        assert_eq!(indexed(67), 0x5f87af);
    }

    #[test]
    fn grayscale_ramp_matches_xterm() {
        assert_eq!(indexed(232), 0x080808);
        assert_eq!(indexed(255), 0xeeeeee);
    }

    #[test]
    fn rgb_packs_channels() {
        assert_eq!(rgb(0x12, 0x34, 0x56), 0x123456);
    }
}
