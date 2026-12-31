//! Interpret VT at the PTY's dimensions, the phone's own while it has the
//! pane's width, then lay out logical lines for the local display.
use super::*;
use std::cell::{Cell, RefCell};
use vt100::{Color, Parser, Screen};

thread_local! {
    static GRID: RefCell<Option<Parser>> = const { RefCell::new(None) };
    // Keep the user's position stable during continuous terminal output.
    static HISTORY: RefCell<Option<Screen>> = const { RefCell::new(None) };
    // As xterm.js: no cursor until the terminal is focused or a program switches screen buffers.
    static CURSOR: Cell<bool> = const { Cell::new(false) };
}
fn switches_buffer(data: &[u8]) -> bool {
    [&b"\x1b[?1049"[..], b"\x1b[?1047", b"\x1b[?47"]
        .iter()
        .any(|mode| data.windows(mode.len()).any(|w| w == *mode))
}
// Colours stay symbolic so the phone's theme resolves them: 0x02000000 is the
// default colour, 0x01000000 | n a palette index, anything else 0x00RRGGBB.
const DEFAULT: u32 = 0x0200_0000;
fn color(c: Color) -> u32 {
    match c {
        Color::Default => DEFAULT,
        Color::Idx(n) => 0x0100_0000 | u32::from(n),
        Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
    }
}
fn number(buf: &mut Vec<u8>, n: usize) {
    buf.extend_from_slice(&(n as u32).to_be_bytes())
}

// Records carry a cell position, style and UTF-8 text. Skip unpainted spaces.
// The header's flags: application cursor keys, cursor hidden, screen buffers switched, bracketed paste.
fn frame(screen: &mut Screen, width: usize, height: usize, skip: usize, switched: bool) -> Vec<u8> {
    let (rows, cols) = screen.size();
    let fixed = width == 0 || screen.alternate_screen();
    let width = if fixed {
        usize::from(cols)
    } else {
        width.max(2)
    };
    let cursor = screen.cursor_position();
    let mut lines = vec![Vec::new()];
    let mut x = 0;
    let mut stop = 1;
    let mut offset = 0;
    // Visit chunks from the live screen backwards. Stop after obtaining the
    // requested history plus a complete logical line at the top.
    let mut chunks = Vec::new();
    loop {
        screen.set_scrollback(offset);
        let actual = screen.scrollback();
        let count = if offset == 0 {
            rows
        } else {
            (actual + rows as usize - offset) as u16
        };
        if count == 0 {
            break;
        }
        let mut chunk = Vec::new();
        for y in 0..count {
            let wrapped = !fixed && screen.row_wrapped(y);
            let mut cells = Vec::new();
            let mut end = 0;
            // A history line keeps the width it was written at, which may be wider than the PTY is now.
            let mut col = 0;
            while let Some(cell) = screen.cell(y, col) {
                col += 1;
                if cell.is_wide_continuation() {
                    continue;
                }
                let col = col - 1;
                // The cursor cell, shown or not: it also anchors the IME's composition.
                let caret = actual == 0 && cursor.0 == y && col == cursor.1.min(cols - 1);
                let painted = caret
                    || cell.has_contents()
                    || cell.inverse()
                    || cell.bgcolor() != Color::Default
                    || cell.underline();
                cells.push((cell.clone(), caret, painted));
                if painted {
                    end = cells.len();
                }
            }
            if !wrapped {
                cells.truncate(end);
            }
            chunk.push((cells, wrapped));
        }
        let at_start = actual < offset;
        chunks.push(chunk);
        offset = actual + usize::from(rows);
        if at_start || (actual >= skip + height && !screen.row_wrapped(0)) {
            break;
        }
    }
    screen.set_scrollback(0);
    for (cells, wrapped) in chunks.into_iter().rev().flatten() {
        for (cell, caret, painted) in cells {
            let advance = if cell.is_wide() { 2 } else { 1 };
            if caret && !cell.has_contents() && x == width {
                continue;
            }
            if x + advance > width {
                x = 0;
                lines.push(Vec::new());
            }
            if painted {
                stop = lines.len();
                let line = lines.last_mut().unwrap();
                number(line, x);
                number(line, color(cell.fgcolor()) as usize);
                number(line, color(cell.bgcolor()) as usize);
                line.push(
                    advance as u8
                        | (cell.bold() as u8) << 2
                        | (cell.underline() as u8) << 3
                        | (cell.italic() as u8) << 4
                        | (cell.inverse() as u8) << 5
                        | (caret as u8) << 6
                        | (cell.dim() as u8) << 7,
                );
                let text = cell.contents().as_bytes();
                number(line, text.len());
                line.extend_from_slice(text);
            }
            x += advance;
        }
        if !wrapped {
            lines.push(Vec::new());
            x = 0;
        }
    }
    let len = if fixed {
        lines.len().saturating_sub(1)
    } else {
        stop
    };
    let skipped = skip.min(len.saturating_sub(height));
    let end = len - skipped;
    let mut result = Vec::new();
    number(&mut result, skipped);
    number(&mut result, width);
    number(
        &mut result,
        usize::from(screen.application_cursor())
            | usize::from(screen.hide_cursor()) << 1
            | usize::from(switched) << 2
            | usize::from(screen.bracketed_paste()) << 3,
    );
    for line in &lines[end.saturating_sub(height)..end] {
        number(&mut result, line.len());
        result.extend_from_slice(line);
    }
    result
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_cmdn_TerminalCanvas_screen(
    mut env: JNIEnv,
    _: JClass,
    op: jint,
    cols: jint,
    rows: jint,
    skip: jint,
    input: JByteArray,
) -> jbyteArray {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        GRID.with(|slot| -> Result<_, Error> {
            let mut parser = slot.borrow_mut();
            let dimensions = || -> Result<(u16, u16), Error> {
                if !(2..=1024).contains(&cols) || !(1..=1000).contains(&rows) {
                    return Err("size".into());
                }
                Ok((rows as u16, cols as u16))
            };
            if op == 0 || op == 1 || op == 4 {
                HISTORY.with(|saved| saved.borrow_mut().take());
            }
            if op == 0 || op == 1 {
                CURSOR.set(false);
            }
            match op {
                0 => {
                    *parser = None;
                }
                1 => {
                    let (r, c) = dimensions()?;
                    *parser = Some(Parser::new(r, c, 2000.min(300000 / c as usize)));
                }
                2 => {
                    let (r, c) = dimensions()?;
                    if let Some(p) = parser.as_mut() {
                        p.screen_mut().set_size(r, c);
                    }
                }
                3 => {
                    if let Some(p) = parser.as_mut() {
                        let data = env.convert_byte_array(input)?;
                        let before = p.screen().alternate_screen();
                        p.process(&data[1..]);
                        if before != p.screen().alternate_screen() || switches_buffer(&data[1..]) {
                            CURSOR.set(true);
                        }
                    }
                }
                // 4 draws the live screen; 5 holds a copy while the user reads back, so output
                // cannot move the text under their finger.
                4 | 5 => {
                    if let Some(p) = parser.as_mut() {
                        let render = |screen: &mut Screen| {
                            frame(
                                screen,
                                cols as usize,
                                rows.max(1) as usize,
                                skip.max(0) as usize,
                                CURSOR.get(),
                            )
                        };
                        let data = if op == 5 {
                            HISTORY.with(|saved| {
                                render(saved.borrow_mut().get_or_insert_with(|| p.screen().clone()))
                            })
                        } else {
                            render(p.screen_mut())
                        };
                        return Ok(env.byte_array_from_slice(&data)?.into_raw());
                    }
                }
                _ => return Err("operation".into()),
            }
            Ok(std::ptr::null_mut())
        })
    }));
    match result {
        Ok(Ok(bytes)) => bytes,
        _ => {
            let _ = env.throw_new(
                "java/lang/IllegalArgumentException",
                "端末の表示を更新できません。",
            );
            std::ptr::null_mut()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn text(data: &[u8]) -> Vec<String> {
        let mut lines = vec![];
        let mut pos = 12;
        let num = |p| u32::from_be_bytes(data[p..p + 4].try_into().unwrap()) as usize;
        while pos < data.len() {
            let end = pos + 4 + num(pos);
            pos += 4;
            let mut line = String::new();
            while pos < end {
                let n = num(pos + 13);
                pos += 17;
                line.push_str(std::str::from_utf8(&data[pos..pos + n]).unwrap());
                pos += n;
            }
            lines.push(line);
        }
        lines
    }
    #[test]
    fn independent_wrap_and_scrollback() {
        let mut p = Parser::new(3, 8, 100);
        p.process(b"abcdefghi\r\n1234\r\n5678\r\nlast");
        assert_eq!(
            text(&frame(p.screen_mut(), 4, 2, 0, true)),
            ["5678", "last"]
        );
        assert_eq!(
            text(&frame(p.screen_mut(), 4, 3, 3, true)),
            ["abcd", "efgh", "i"]
        );
        assert_eq!(
            text(&frame(p.screen_mut(), 10, 4, 0, true)),
            ["abcdefghi", "1234", "5678", "last"]
        );
        assert_eq!(p.screen().size(), (3, 8));
        assert_eq!(p.screen().scrollback(), 0);
    }
    #[test]
    fn history_reaches_the_oldest_line_and_returns_to_live_output() {
        let mut p = Parser::new(4, 12, 100);
        for n in 0..60 {
            p.process(format!("line{n}\r\n").as_bytes());
        }
        assert_eq!(
            text(&frame(p.screen_mut(), 12, 3, 999, true)),
            ["line0", "line1", "line2"]
        );
        assert_eq!(
            text(&frame(p.screen_mut(), 12, 3, 30, true)),
            ["line28", "line29", "line30"]
        );
        assert_eq!(
            text(&frame(p.screen_mut(), 12, 3, 0, true)),
            ["line58", "line59", ""]
        );
    }
    #[test]
    fn colours_and_attributes_stay_symbolic_for_the_theme() {
        let mut p = Parser::new(2, 10, 10);
        p.process(b"\x1b[2;7;31;48;2;1;2;3ma\x1b[0m\x1b[1;38;5;200mb");
        let data = frame(p.screen_mut(), 10, 2, 0, true);
        let num = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
        // Header, line length, then the first record: x, fg, bg, style.
        assert_eq!((num(16), num(20), num(24)), (0, 0x0100_0001, 0x0001_0203));
        assert_eq!(data[28], 1 | 1 << 5 | 1 << 7);
        let second = 16 + 17 + 1;
        assert_eq!((num(second), num(second + 4)), (1, 0x0100_00c8));
        assert_eq!((num(second + 8), data[second + 12]), (DEFAULT, 1 | 1 << 2));
        // The cursor follows "b" on the live screen.
        assert_eq!(data[second + 18 + 12] & 1 << 6, 1 << 6);
    }
    #[test]
    fn history_keeps_its_width_after_the_pty_narrows() {
        let mut p = Parser::new(2, 10, 10);
        p.process(b"0123456789\r\nnext\r\nlast");
        // The phone takes the width: older lines are not cut at the new one.
        p.screen_mut().set_size(2, 4);
        assert_eq!(
            text(&frame(p.screen_mut(), 4, 6, 0, true)),
            ["0123", "4567", "89", "next", "last"]
        );
    }
    #[test]
    fn wide_text_and_alternate_screen() {
        let mut p = Parser::new(2, 10, 10);
        p.process("あいう".as_bytes());
        assert_eq!(text(&frame(p.screen_mut(), 4, 2, 0, true)), ["あい", "う"]);
        p.process(b"\x1b[?1049h\x1b[Habcdef");
        assert_eq!(text(&frame(p.screen_mut(), 3, 2, 0, true))[0], "abcdef");
    }
    #[test]
    fn cursor_cell_and_flags_for_the_view() {
        let mut p = Parser::new(2, 10, 10);
        p.process(b"ab\x1b[?1h\x1b[?25l\x1b[?2004h");
        let data = frame(p.screen_mut(), 10, 2, 0, true);
        // The hidden cursor still marks its cell, after "b".
        assert_eq!(data[16 + 2 * 18 + 12] & 1 << 6, 1 << 6);
        assert_eq!(
            u32::from_be_bytes(data[8..12].try_into().unwrap()),
            1 | 2 | 4 | 8
        );
        assert!(switches_buffer(b"x\x1b[?1049h") && switches_buffer(b"\x1b[?47l"));
        assert!(!switches_buffer(b"\x1b[?25h"));
    }
}
