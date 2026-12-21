//! This crate parses a terminal byte stream and provides an in-memory
//! representation of the rendered contents.
//!
//! # Overview
//!
//! This is essentially the terminal parser component of a graphical terminal
//! emulator pulled out into a separate crate. Although you can use this crate
//! to build a graphical terminal emulator, it also contains functionality
//! necessary for implementing terminal applications that want to run other
//! terminal applications - programs like `screen` or `tmux` for example.
//!
//! # Synopsis
//!
//! ```
//! let mut parser = vt100::Parser::new(24, 80, 0);
//!
//! let screen = parser.screen().clone();
//! parser.process(b"this text is \x1b[31mRED\x1b[m");
//! assert_eq!(
//!     parser.screen().cell(0, 13).unwrap().fgcolor(),
//!     vt100::Color::Idx(1),
//! );
//!
//! let screen = parser.screen().clone();
//! parser.process(b"\x1b[3D\x1b[32mGREEN");
//! assert_eq!(
//!     parser.screen().contents_formatted(),
//!     &b"\x1b[?25h\x1b[m\x1b[H\x1b[Jthis text is \x1b[32mGREEN"[..],
//! );
//! assert_eq!(
//!     parser.screen().contents_diff(&screen),
//!     &b"\x1b[1;14H\x1b[32mGREEN"[..],
//! );
//! ```

#![warn(missing_docs)]
#![warn(clippy::cargo)]
#![warn(clippy::pedantic)]
#![warn(clippy::nursery)]
#![warn(clippy::as_conversions)]
#![warn(clippy::get_unwrap)]
#![allow(clippy::cognitive_complexity)]
#![allow(clippy::missing_const_for_fn)]
#![allow(clippy::similar_names)]
#![allow(clippy::struct_excessive_bools)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::too_many_lines)]
#![allow(clippy::type_complexity)]

mod attrs;
mod callbacks;
mod cell;
mod grid;
mod parser;
mod perform;
mod row;
mod screen;
pub mod sgr;
mod term;

pub use attrs::Color;
pub use callbacks::Callbacks;
pub use cell::Cell;
pub use parser::Parser;
pub use screen::{MouseProtocolEncoding, MouseProtocolMode, Screen};

#[cfg(test)]
mod tests {
    use super::Parser;

    // Upstream #28 / 28f67b3 (field repro 2026-11-06: gpu pty-holder panic
    // "index out of bounds: the len is 51 but the index is 51" at
    // row.rs clear_wide after a new viewer resized mid-wide-char): a
    // shrinking resize can leave a wide cell at the last column with no
    // continuation; the next CSI K walks erase -> clear_wide which used
    // to index cells[col + 1] past the end.
    #[test]
    fn clear_wide_survives_shrunk_row_truncating_a_wide_char() {
        let mut parser = Parser::new(2, 4, 0);
        parser.process("你".as_bytes());
        parser.screen_mut().set_size(2, 1);
        parser.process(b"\x1b[K");
    }

    // Upstream eb7deba: an orphaned wide cell in a one-column row made
    // erase derive cols() - 2 and underflow. saturating_sub fixes it.
    #[test]
    fn erase_wide_cell_in_one_column_row_does_not_underflow() {
        let mut parser = Parser::new(1, 4, 0);
        parser.process("你".as_bytes());
        parser.screen_mut().set_size(1, 1);
        parser.process(b"\x1b[K");
    }

    #[test]
    fn sgr_decorations_and_color_groups_preserve_xterm_attributes() {
        for input in [
            "\x1b[1;2;3;4:3;58;2;4;42;102;5;7;8;9;53mX",
            "\x1b[2;1;3;4:3;58:2::4:42:102;5;7;8;9;53mX",
        ] {
            let mut parser = Parser::new(2, 20, 2);
            parser.process(input.as_bytes());
            let cell = parser.screen().cell(0, 0).unwrap();
            assert!(cell.bold() && cell.dim() && cell.italic() && cell.underline() && cell.inverse());
            assert_eq!(cell.bgcolor(), super::Color::Default);
            assert_eq!(cell.attrs().underline_style, 3);
            assert_eq!(cell.attrs().underline_color, super::Color::Rgb(4, 42, 102));
            let attrs = parser.screen().attributes_formatted();
            assert_eq!(attrs, b"\x1b[m\x1b[1;2;3;4:3;7;58;2;4;42;102;5;8;9;53m");
            let mut replay = Parser::new(2, 20, 2);
            replay.process(&parser.screen().state_formatted());
            assert_eq!(replay.screen().cell(0, 0), Some(cell));
            parser.process(b"\x1b[22;23;24;25;27;28;29;55;59mY");
            assert_eq!(parser.screen().cell(0, 1).unwrap().attrs(),
                &super::attrs::Attrs::default());
        }
        for (sequence, style) in [("4:0", 0), ("4:1", 1), ("4:2", 2),
            ("4:3", 3), ("4:4", 4), ("4:5", 5), ("4:6", 1), ("21", 2)] {
            let mut parser = Parser::new(2, 20, 0);
            parser.process(format!("\x1b[{sequence}mX").as_bytes());
            assert_eq!(parser.screen().cell(0, 0).unwrap().attrs().underline_style, style);
        }
    }

    #[test]
    fn sgr_color_operands_are_atomic_for_all_three_targets() {
        for target in [38, 48, 58] {
            for level in [0, 1, 2, 4, 7, 8, 9, 21, 31, 42, 53, 102, 255] {
                for operands in [format!("{target};2;{level};{level};{level}"),
                    format!("{target}:2::{level}:{level}:{level}"),
                    format!("{target};2::{level}:{level}:{level}"),
                    format!("{target};5;{level}"), format!("{target}:5:{level}")] {
                    let mut parser = Parser::new(2, 20, 0);
                    parser.process(format!("\x1b[{operands}mX").as_bytes());
                    let cell = parser.screen().cell(0, 0).unwrap();
                    assert_eq!(cell.attrs().mode, 0, "{operands}");
                    assert_eq!(cell.attrs().underline_style, 0, "{operands}");
                    if target != 48 { assert_eq!(cell.bgcolor(), super::Color::Default); }
                    if target != 38 { assert_eq!(cell.fgcolor(), super::Color::Default); }
                }
            }
        }
    }

    #[test]
    fn hyperlinks_preserve_wide_combining_semicolons_and_upstream_formatting()
    {
        let mut linked = Parser::new(3, 24, 3);
        linked.process("\x1b]8;id=one;https://example.com/a;b\x1b\\中e\u{301}\x1b[mx\x1b]8;;\x07z".as_bytes());
        let mut plain = Parser::new(3, 24, 3);
        plain.process("中e\u{301}\x1b[mxz".as_bytes());
        assert_eq!(
            linked.screen().state_formatted(),
            plain.screen().state_formatted()
        );
        assert_eq!(
            linked.screen().rows_formatted(0, 24).collect::<Vec<_>>(),
            plain.screen().rows_formatted(0, 24).collect::<Vec<_>>()
        );
        for col in 0..4 {
            assert_eq!(
                linked.screen().hyperlink(0, col),
                Some("https://example.com/a;b")
            );
        }
        assert_eq!(linked.screen().hyperlink(0, 4), None);
        for styled in [false, true] {
            let rows = if styled {
                linked
                    .screen()
                    .rows_formatted_with_hyperlinks(0, 24)
                    .collect::<Vec<_>>()
            } else {
                linked
                    .screen()
                    .rows_with_hyperlinks(0, 24)
                    .collect::<Vec<_>>()
            };
            let mut replay = Parser::new(3, 24, 3);
            for (row, bytes) in rows.iter().enumerate() {
                replay.process(format!("\x1b[{};1H", row + 1).as_bytes());
                replay.process(bytes);
            }
            assert_eq!(
                replay.screen().contents(),
                linked.screen().contents()
            );
            for col in 0..5 {
                assert_eq!(
                    replay.screen().hyperlink(0, col),
                    linked.screen().hyperlink(0, col)
                );
            }
            assert!(
                replay.screen().hyperlink_formatted().is_empty(),
                "each row closes its link pen"
            );
        }
    }

    #[test]
    fn hyperlink_metadata_follows_overwrite_erase_insert_delete_and_scroll() {
        let mut p = Parser::new(2, 12, 4);
        p.process(b"\x1b]8;;https://example.com/old\x1b\\abc\x1b]8;;\x1b\\");
        p.process(b"\r\x1b]8;;https://example.com/new\x07a\x1b]8;;\x07");
        assert_eq!(
            p.screen().hyperlink(0, 0),
            Some("https://example.com/new")
        );
        p.process(b"\x1b[@"); // insert a blank at column 1
        assert_eq!(p.screen().hyperlink(0, 1), None);
        assert_eq!(
            p.screen().hyperlink(0, 2),
            Some("https://example.com/old")
        );
        p.process(b"\x1b[P\x1b[X"); // delete blank, then erase b
        assert_eq!(p.screen().hyperlink(0, 1), None);
        assert_eq!(
            p.screen().hyperlink(0, 2),
            Some("https://example.com/old")
        );
        p.process(b"\r\nnext\r\nlast");
        assert_eq!(p.screen().hyperlink(0, 0), None);
        p.screen_mut().set_scrollback(1);
        assert_eq!(
            p.screen().hyperlink(0, 0),
            Some("https://example.com/new")
        );
        p.screen_mut().set_scrollback(0);
        p.process(
            b"\x1b[?1049h\x1b]8;;https://example.com/alt\x07Q\x1b]8;;\x07",
        );
        assert_eq!(
            p.screen().hyperlink(0, 0),
            Some("https://example.com/alt")
        );
        p.process(b"\x1b[?1049l");
        assert_eq!(p.screen().hyperlink(0, 0), None);
        p.process(b"\x1bc");
        assert!(p.screen().hyperlink_formatted().is_empty());
    }

    #[test]
    fn hyperlink_metadata_is_removed_with_either_half_of_a_wide_glyph() {
        for tail in ["\x1b[1;2H!", "\x1b[1;2H\x1b[X", "\x1b[1;1H\x1b[K"] {
            let mut p = Parser::new(2, 8, 0);
            p.process(
                "\x1b]8;;https://example.com/wide\x07中\x1b]8;;\x07"
                    .as_bytes(),
            );
            p.process(tail.as_bytes());
            assert_eq!(p.screen().hyperlink(0, 0), None);
            assert_eq!(p.screen().hyperlink(0, 1), None);
        }
        let mut p = Parser::new(2, 8, 0);
        p.process(b"\x1b]8;;https://example.com/a\x07abcdefgh\x1b]8;;\x07");
        p.screen_mut().set_size(2, 4);
        assert_eq!(p.screen().hyperlink(0, 3), Some("https://example.com/a"));
        p.screen_mut().set_size(2, 8);
        assert_eq!(p.screen().hyperlink(0, 4), None);
    }

    #[test]
    fn wrapping_at_bottom_of_one_row_screen_does_not_panic() {
        let mut parser = Parser::new(1, 1, 0);
        parser.process(b"ab");

        assert_eq!(parser.screen().size(), (1, 1));
        assert_eq!(parser.screen().cell(0, 0).expect("cell").contents(), "b");
    }

    /// oh-my-term snapshot V2 M5: the deferred-wrap position is observable
    /// (cursor logically one past the right edge), and BS from there is
    /// the vt100/xterm divergence case (xterm restricts to cols-1 then
    /// decrements; vt100 only decrements).
    #[test]
    fn deferred_wrap_is_observable_and_bs_from_it_diverges() {
        let mut parser = Parser::new(2, 5, 0);
        parser.process(b"ABCDE");
        assert_eq!(parser.screen().cursor_position(), (0, 5));
        assert!(parser.screen().wrap_pending(), "cursor sits one past the edge");
        assert!(!parser.screen().cursor_edge_divergence());

        parser.process(b"\x08");
        assert_eq!(parser.screen().cursor_position(), (0, 4));
        assert!(
            parser.screen().cursor_edge_divergence(),
            "BS at the deferred position — recorded"
        );

        // The flag is sticky for the parser's lifetime.
        parser.process(b"\r\nx");
        assert!(parser.screen().cursor_edge_divergence());
    }

    /// BS from a NORMAL (non-deferred) column is the common no-op case:
    /// both emulators agree, no divergence recorded.
    #[test]
    fn bs_from_normal_column_records_no_divergence() {
        let mut parser = Parser::new(2, 5, 0);
        parser.process(b"AB\x08");
        assert_eq!(parser.screen().cursor_position(), (0, 1));
        assert!(!parser.screen().cursor_edge_divergence());
    }

    /// Code-review P0-1 (M5): TAB from the deferred position — vt100
    /// clamps to cols-1 (destroying the pending wrap) while xterm keeps
    /// the deferred position, so a later glyph lands on different rows.
    #[test]
    fn tab_from_deferred_position_diverges() {
        let mut parser = Parser::new(2, 5, 0);
        parser.process(b"ABCDE\t");
        assert_eq!(parser.screen().cursor_position(), (0, 4), "vt100 clamps");
        assert!(
            parser.screen().cursor_edge_divergence(),
            "TAB at the deferred position — recorded"
        );
    }

    /// Code-review P0-1 (M5): LF from the deferred position — vt100
    /// keeps the column, xterm clamps it. The codex counterexample
    /// `ABCDE\nX\r` renders X on different rows between live xterm and a
    /// cursor-replay built from vt100's position.
    #[test]
    fn lf_from_deferred_position_diverges() {
        let mut parser = Parser::new(4, 5, 0);
        parser.process(b"ABCDE\n");
        assert_eq!(parser.screen().cursor_position(), (1, 5), "vt100 keeps col");
        assert!(
            parser.screen().cursor_edge_divergence(),
            "LF at the deferred position — recorded"
        );
    }

    /// The same audit covers the remaining diverging movers and line
    /// editors (codex r2 P0-1: VPA clamps in xterm, ICH/DCH/ECH edit at
    /// the clamped column, IL/DL home the column — vt100 keeps the
    /// deferred column through all of them).
    #[test]
    fn ri_csi_moves_and_line_edits_from_deferred_position_diverge() {
        for tail in [
            &b"\x1bM"[..], &b"\x1b[A"[..], &b"\x1b[B"[..], &b"\x1b[2d"[..],
            &b"\x1b[X"[..], &b"\x1b[P"[..], &b"\x1b[@"[..],
            &b"\x1b[L"[..], &b"\x1b[M"[..],
        ] {
            let mut parser = Parser::new(4, 5, 0);
            parser.process(b"ABCDE");
            parser.process(tail);
            assert!(
                parser.screen().cursor_edge_divergence(),
                "deferred op {:?} — recorded",
                String::from_utf8_lossy(tail)
            );
        }
    }

    /// CUF is measured IDENTICAL from the deferred position (both
    /// emulators end at cols-1) — it must NOT poison the axis (codex r2
    /// P2: every wrapped-line CUF would otherwise needlessly un-full).
    #[test]
    fn cuf_from_deferred_position_does_not_diverge() {
        let mut parser = Parser::new(2, 5, 0);
        parser.process(b"ABCDE\x1b[C");
        assert_eq!(parser.screen().cursor_position(), (0, 4));
        assert!(!parser.screen().cursor_edge_divergence());
    }

    /// Printing from the deferred position wraps to the next row head in
    /// BOTH emulators — the common autowrap path must NOT poison the
    /// axis (every wrapped line of output would otherwise be unfull).
    #[test]
    fn print_from_deferred_position_does_not_diverge() {
        let mut parser = Parser::new(2, 5, 0);
        parser.process(b"ABCDEX");
        assert_eq!(parser.screen().cursor_position(), (1, 1));
        assert!(!parser.screen().cursor_edge_divergence());
    }

    /// CR and CRLF clear the pending wrap identically in both emulators
    /// — the most common shell pattern must stay clean.
    #[test]
    fn cr_from_deferred_position_does_not_diverge() {
        let mut parser = Parser::new(2, 5, 0);
        parser.process(b"ABCDE\r\nabc");
        assert_eq!(parser.screen().cursor_position(), (1, 3));
        assert!(!parser.screen().cursor_edge_divergence());
    }
}
