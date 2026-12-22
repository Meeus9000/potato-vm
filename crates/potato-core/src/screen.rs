//! Looks at the VM's screen, to see where typed text ends up.

use std::fs;

use anyhow::{Context, Result};

use crate::Vm;

pub struct Screen {
    width: usize,
    height: usize,
    /// Three bytes per pixel.
    pixels: Vec<u8>,
}

impl Screen {
    pub fn of(vm: &Vm) -> Result<Self> {
        let path = vm.home.join("screen.ppm");
        vm.connect()?.save_screen(&path)?;
        let picture = fs::read(&path)?;
        let _ = fs::remove_file(&path);
        Self::parse(&picture).context("QEMU made an unknown kind of picture")
    }

    /// Reads "P6", the width, the height and 255, each followed by white space.
    fn parse(picture: &[u8]) -> Option<Self> {
        let mut parts = picture.splitn(4, |byte| byte.is_ascii_whitespace());
        let mut number = || str::from_utf8(parts.next()?).ok()?.parse().ok();
        if !picture.starts_with(b"P6") {
            return None;
        }
        let _: Option<usize> = number();
        let (width, height) = (number()?, number()?);
        let pixels = parts.next()?.strip_prefix(b"255\n")?.to_vec();
        (pixels.len() == width * height * 3).then_some(Self {
            width,
            height,
            pixels,
        })
    }

    /// Whether all changes since then are on one line, as when text is typed.
    pub fn has_new_line_of_text(&self, before: &Self) -> bool {
        if (self.width, self.height) != (before.width, before.height) {
            return false;
        }
        let changed = self
            .pixels
            .chunks(3)
            .zip(before.pixels.chunks(3))
            .enumerate()
            .filter(|(_, (new, old))| new != old)
            .map(|(index, _)| (index % self.width, index / self.width));
        let Some((left, right, top, bottom)) = changed.fold(None, |area, (x, y)| {
            let (left, right, top, bottom) = area.unwrap_or((x, x, y, y));
            Some((left.min(x), right.max(x), top.min(y), bottom.max(y)))
        }) else {
            return false;
        };
        let (width, height) = (right - left + 1, bottom - top + 1);
        height <= self.height / 24 && width >= height * 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(white: impl Fn(usize, usize) -> bool) -> Screen {
        let mut picture = b"P6\n1280 720\n255\n".to_vec();
        for y in 0..720 {
            for x in 0..1280 {
                picture.extend([if white(x, y) { 255 } else { 10 }; 3]);
            }
        }
        Screen::parse(&picture).unwrap()
    }

    #[test]
    fn tells_typed_text_from_other_changes() {
        let empty = screen(|_, _| false);
        let area = |width: usize, height: usize| {
            screen(move |x, y| (100..100 + width).contains(&x) && (90..90 + height).contains(&y))
        };
        assert!(area(180, 13).has_new_line_of_text(&empty));
        // A window, a chosen row in a list, a cursor, and nothing at all.
        for (width, height) in [(480, 445), (440, 92), (8, 15), (0, 0)] {
            assert!(!area(width, height).has_new_line_of_text(&empty));
        }
    }

    #[test]
    fn refuses_other_pictures() {
        assert!(Screen::parse(b"P6\n2 2\n255\n123").is_none());
        assert!(Screen::parse(b"\x89PNG").is_none());
    }
}
