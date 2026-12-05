/// Shared aligned ASCII column table formatter for POSIX CLI commands (`cam ls`, `cam scan`, `storage ls`).
pub fn format_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    if headers.is_empty() {
        return String::new();
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (idx, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(idx) {
                *w = (*w).max(cell.chars().count());
            }
        }
    }

    let mut out = String::new();
    let last_col = headers.len().saturating_sub(1);

    for (idx, h) in headers.iter().enumerate() {
        if idx > 0 {
            out.push_str("  ");
        }
        out.push_str(h);
        if idx < last_col {
            let pad = widths[idx].saturating_sub(h.chars().count());
            for _ in 0..pad {
                out.push(' ');
            }
        }
    }
    out.push('\n');

    for (idx, &w) in widths.iter().enumerate() {
        if idx > 0 {
            out.push_str("  ");
        }
        for _ in 0..w {
            out.push('-');
        }
    }
    out.push('\n');

    for row in rows {
        for (idx, &width) in widths.iter().enumerate() {
            if idx > 0 {
                out.push_str("  ");
            }
            let cell = row.get(idx).map(String::as_str).unwrap_or("");
            out.push_str(cell);
            if idx < last_col {
                let pad = width.saturating_sub(cell.chars().count());
                for _ in 0..pad {
                    out.push(' ');
                }
            }
        }
        out.push('\n');
    }
    out
}
