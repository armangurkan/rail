//! Decode the actual terminal byte stream; no product render function is called.

use unicode_width::UnicodeWidthChar;

pub(super) fn screen(bytes: &[u8], cols: usize, rows: usize) -> String {
    let mut grid = Grid {
        cells: vec![vec![' '; cols]; rows],
        row: 0,
        col: 0,
    };
    let text = String::from_utf8_lossy(bytes);
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\x1b' {
            if chars.next_if_eq(&'[').is_some() {
                let mut parameters = String::new();
                for character in chars.by_ref() {
                    if ('@'..='~').contains(&character) {
                        grid.command(character, &parameters);
                        break;
                    }
                    parameters.push(character);
                }
            } else if chars.next_if_eq(&']').is_some() {
                while let Some(character) = chars.next() {
                    if character == '\x07'
                        || (character == '\x1b' && chars.next_if_eq(&'\\').is_some())
                    {
                        break;
                    }
                }
            } else {
                chars.next();
            }
        } else {
            grid.write(character);
        }
    }
    grid.cells
        .into_iter()
        .map(|row| {
            row.into_iter()
                .filter(|character| *character != '\0')
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct Grid {
    cells: Vec<Vec<char>>,
    row: usize,
    col: usize,
}

impl Grid {
    fn command(&mut self, command: char, parameters: &str) {
        let values: Vec<usize> = parameters
            .split(';')
            .map(|part| part.parse().unwrap_or(0))
            .collect();
        let first = values.first().copied().unwrap_or(0);
        let amount = first.max(1);
        match command {
            'H' | 'f' => {
                self.row = amount - 1;
                self.col = values.get(1).copied().unwrap_or(1).max(1) - 1;
            }
            'A' => self.row = self.row.saturating_sub(amount),
            'B' => self.row = self.row.saturating_add(amount),
            'C' => self.col = self.col.saturating_add(amount),
            'D' => self.col = self.col.saturating_sub(amount),
            'G' => self.col = amount - 1,
            'd' => self.row = amount - 1,
            'J' if first == 2 || first == 3 => self.clear(),
            'h' if parameters == "?1049" => {
                self.clear();
                self.row = 0;
                self.col = 0;
            }
            'K' => self.clear_line(first),
            _ => {}
        }
    }

    fn clear(&mut self) {
        self.cells.iter_mut().for_each(|row| row.fill(' '));
    }

    fn clear_line(&mut self, mode: usize) {
        if let Some(row) = self.cells.get_mut(self.row) {
            let end = row.len();
            let range = match mode {
                1 => 0..self.col.saturating_add(1).min(end),
                2 => 0..end,
                _ => self.col.min(end)..end,
            };
            row[range].fill(' ');
        }
    }

    fn write(&mut self, character: char) {
        match character {
            '\r' => {
                self.col = 0;
                return;
            }
            '\n' => {
                self.row = self.row.saturating_add(1);
                return;
            }
            '\x08' => {
                self.col = self.col.saturating_sub(1);
                return;
            }
            _ => {}
        }
        let width = character.width().unwrap_or(0);
        if width == 0 {
            return;
        }
        if let Some(row) = self.cells.get_mut(self.row) {
            if let Some(cell) = row.get_mut(self.col) {
                *cell = character;
            }
            if width == 2
                && let Some(cell) = row.get_mut(self.col.saturating_add(1))
            {
                *cell = '\0';
            }
        }
        self.col = self.col.saturating_add(width);
    }
}
