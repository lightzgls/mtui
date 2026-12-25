//! The text of a script, read piece by piece.
//!
//! It is three megabytes, of which hardly any ever runs. Keeping it in memory
//! would take more than everything the script creates.

use std::io::{Read, Result, Seek, SeekFrom};
use std::rc::Rc;

pub trait Text: Read + Seek {}
impl<T: Read + Seek> Text for T {}

pub struct Source {
    text: Box<dyn Text>,
    length: usize,
    window: Part,
}

/// Where in the script a piece of it starts, and the piece.
pub type Part = (usize, Rc<Vec<u8>>);

const WINDOW: usize = 64 << 10;

impl Source {
    pub fn new(mut text: Box<dyn Text>) -> Result<Self> {
        let length = text.seek(SeekFrom::End(0))? as usize;
        Ok(Self { text, length, window: Part::default() })
    }

    pub fn len(&self) -> usize { self.length }

    pub fn part(&mut self, from: usize, to: usize) -> Result<Part> {
        let mut part = vec![0; to.min(self.length).saturating_sub(from)];
        self.text.seek(SeekFrom::Start(from as u64))?;
        self.text.read_exact(&mut part)?;
        Ok((from, Rc::new(part)))
    }

    /// A piece that contains `at`. Asked again for the `same` place, it is
    /// twice as long as before.
    pub fn around(&mut self, at: usize, same: bool) -> Result<Part> {
        let (start, piece) = &self.window;
        if same || !(*start..start + piece.len()).contains(&at) {
            let size = if same && *start == at { piece.len() * 2 } else { WINDOW };
            self.window = Part::default();
            self.window = self.part(at, at + size)?;
        }
        Ok(self.window.clone())
    }

    pub fn ends(&self, part: &Part) -> bool { part.0 + part.1.len() >= self.length }

    /// The five digits after the first of `names` that has any.
    pub fn digits(&mut self, names: &[&[u8]]) -> Result<Option<u32>> {
        for name in names {
            let mut at = 0;
            while at < self.length {
                // One piece overlaps the next, so that nothing is cut in two.
                let (_, piece) = self.part(at, at + WINDOW + name.len() + 5)?;
                let found = piece.windows(name.len() + 5).find(|text| text.starts_with(name))
                    .and_then(|text| std::str::from_utf8(&text[name.len()..]).ok()?.parse().ok());
                if found.is_some() { return Ok(found); }
                at += WINDOW;
            }
        }
        Ok(None)
    }
}
