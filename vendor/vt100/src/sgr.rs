//! Shared xterm-compatible SGR color operand parsing for snapshot producers.

/// Read one 38/48/58 group, returning its color and the number of top-level
/// parameters consumed. Colon subparameters never become standalone commands.
pub fn extended_color(params: &[&[u16]]) -> (Option<crate::Color>, usize) {
    if params.is_empty() || params.iter().any(|group| group.is_empty()) {
        return (None, params.len());
    }
    let mut values = [0u16; 6];
    let mut advance = 0;
    let mut color_space = 0;
    loop {
        values[advance + color_space] = params[advance][0];
        if params[advance].len() > 1 {
            for (i, value) in params[advance][1..].iter().enumerate() {
                if values[1] == 5 {
                    color_space = 1;
                }
                let slot = advance + i + 1 + color_space;
                if slot >= values.len() {
                    break;
                }
                values[slot] = *value;
            }
            break;
        }
        if (values[1] == 5 && advance + color_space >= 2)
            || (values[1] == 2 && advance + color_space >= 5)
        {
            break;
        }
        if values[1] != 0 {
            color_space = 1;
        }
        advance += 1;
        if advance >= params.len() || advance + color_space >= values.len() {
            break;
        }
    }
    let color = match values[1] {
        2 => Some(crate::Color::Rgb(
            values[3] as u8,
            values[4] as u8,
            values[5] as u8,
        )),
        5 => Some(crate::Color::Idx(values[3] as u8)),
        _ => None,
    };
    (color, (advance + 1).min(params.len()))
}
