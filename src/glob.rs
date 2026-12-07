//! The glob matcher behind `find` and `search`. Four rules, matched against a whole relative
//! path: `?` is one character other than `/`; `*` is any run without `/`; `**` is any run;
//! `**/` also matches nothing. Every other character matches itself.

/// Whether `path` matches `pattern` in full.
pub fn matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let path: Vec<char> = path.chars().collect();
    step(&pattern, &path)
}

fn step(pattern: &[char], path: &[char]) -> bool {
    match pattern {
        [] => path.is_empty(),
        ['*', '*', '/', rest @ ..] => {
            // `**/` matches nothing, or any prefix that ends at a separator.
            step(rest, path)
                || (0..path.len()).any(|i| path[i] == '/' && step(rest, &path[i + 1..]))
        }
        ['*', '*', rest @ ..] => (0..=path.len()).any(|i| step(rest, &path[i..])),
        ['*', rest @ ..] => {
            let run = path.iter().take_while(|c| **c != '/').count();
            (0..=run).any(|i| step(rest, &path[i..]))
        }
        ['?', rest @ ..] => match path {
            [c, tail @ ..] if *c != '/' => step(rest, tail),
            _ => false,
        },
        [literal, rest @ ..] => match path {
            [c, tail @ ..] if c == literal => step(rest, tail),
            _ => false,
        },
    }
}
