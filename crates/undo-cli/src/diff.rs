//! A small unified-diff renderer, so `undo diff` does not need `diff(1)`.

const CONTEXT: usize = 3;
const MAX_LINES: usize = 20_000;

pub fn is_binary(data: &[u8]) -> bool {
    data.iter().take(8192).any(|&b| b == 0)
}

fn lines(data: &[u8]) -> Vec<&[u8]> {
    let mut out: Vec<&[u8]> = data.split(|&b| b == b'\n').collect();
    // a trailing newline produces one empty tail element, not a line
    if out.last().map(|l| l.is_empty()).unwrap_or(false) {
        out.pop();
    }
    out
}

/// Longest common subsequence table, capped so a huge file cannot eat
/// gigabytes of memory.
fn lcs(a: &[&[u8]], b: &[&[u8]]) -> Option<Vec<u32>> {
    let (n, m) = (a.len(), b.len());
    if n.saturating_mul(m) > 4_000_000 {
        return None;
    }
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * (m + 1) + j] = if a[i] == b[j] {
                table[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                table[(i + 1) * (m + 1) + j].max(table[i * (m + 1) + j + 1])
            };
        }
    }
    Some(table)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Edit {
    Keep(usize, usize),
    Del(usize),
    Ins(usize),
}

fn edit_script(a: &[&[u8]], b: &[&[u8]]) -> Vec<Edit> {
    let Some(table) = lcs(a, b) else {
        let mut out: Vec<Edit> = (0..a.len()).map(Edit::Del).collect();
        out.extend((0..b.len()).map(Edit::Ins));
        return out;
    };
    let (n, m) = (a.len(), b.len());
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(Edit::Keep(i, j));
            i += 1;
            j += 1;
        } else if table[(i + 1) * (m + 1) + j] >= table[i * (m + 1) + j + 1] {
            out.push(Edit::Del(i));
            i += 1;
        } else {
            out.push(Edit::Ins(j));
            j += 1;
        }
    }
    while i < n {
        out.push(Edit::Del(i));
        i += 1;
    }
    while j < m {
        out.push(Edit::Ins(j));
        j += 1;
    }
    out
}

/// Renders a unified diff, or a one-line summary when the input is binary
/// or too large to align.
pub fn unified(old: &[u8], new: &[u8], old_name: &str, new_name: &str) -> String {
    if is_binary(old) || is_binary(new) {
        return format!("Binary files {old_name} and {new_name} differ\n");
    }
    let a = lines(old);
    let b = lines(new);
    if a.len() > MAX_LINES || b.len() > MAX_LINES {
        return format!(
            "--- {old_name}\n+++ {new_name}\n@@ file too large to diff ({} -> {} lines) @@\n",
            a.len(),
            b.len()
        );
    }
    let script = edit_script(&a, &b);
    let changed: Vec<usize> = script
        .iter()
        .enumerate()
        .filter(|(_, e)| !matches!(e, Edit::Keep(_, _)))
        .map(|(i, _)| i)
        .collect();
    if changed.is_empty() {
        return String::new();
    }

    // position of each edit in (old, new) coordinates before it applies
    let mut pos = Vec::with_capacity(script.len() + 1);
    let (mut oi, mut ni) = (0usize, 0usize);
    for e in &script {
        pos.push((oi, ni));
        match e {
            Edit::Keep(..) => {
                oi += 1;
                ni += 1;
            }
            Edit::Del(_) => oi += 1,
            Edit::Ins(_) => ni += 1,
        }
    }
    pos.push((oi, ni));

    let mut out = format!("--- {old_name}\n+++ {new_name}\n");
    let mut idx = 0;
    while idx < changed.len() {
        let start = changed[idx].saturating_sub(CONTEXT);
        let mut end = changed[idx];
        while idx + 1 < changed.len() && changed[idx + 1] <= end + 2 * CONTEXT + 1 {
            idx += 1;
            end = changed[idx];
        }
        let stop = (end + CONTEXT + 1).min(script.len());
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            pos[start].0 + 1,
            pos[stop].0 - pos[start].0,
            pos[start].1 + 1,
            pos[stop].1 - pos[start].1
        ));
        for e in &script[start..stop] {
            match e {
                Edit::Keep(i, _) => out.push_str(&format!(" {}\n", String::from_utf8_lossy(a[*i]))),
                Edit::Del(i) => out.push_str(&format!("-{}\n", String::from_utf8_lossy(a[*i]))),
                Edit::Ins(j) => out.push_str(&format!("+{}\n", String::from_utf8_lossy(b[*j]))),
            }
        }
        idx += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_is_empty() {
        assert_eq!(unified(b"a\nb\n", b"a\nb\n", "x", "y"), "");
    }

    #[test]
    fn one_line_change() {
        let d = unified(b"a\nb\nc\n", b"a\nB\nc\n", "old", "new");
        assert!(d.contains("-b\n"), "{d}");
        assert!(d.contains("+B\n"), "{d}");
        assert!(d.contains("@@ -1,3 +1,3 @@"), "{d}");
    }

    #[test]
    fn binary_shortcut() {
        let d = unified(b"a\0b", b"a\0c", "old", "new");
        assert!(d.starts_with("Binary files"));
    }
}
