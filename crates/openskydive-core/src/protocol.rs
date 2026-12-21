use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// Coordinate system used by emitted model actions.
/// Normalized1000 maps `[0, 1000]` onto `[0, screen_w)` and `[0, screen_h)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordSpace {
    Normalized1000,
    Pixels,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Click { x: i32, y: i32 },
    DoubleClick { x: i32, y: i32 },
    RightClick { x: i32, y: i32 },
    MiddleClick { x: i32, y: i32 },
    Move { x: i32, y: i32 },
    Drag { x1: i32, y1: i32, x2: i32, y2: i32 },
    Type { text: String },
    Key { chord: String },
    Scroll { dx: i32, dy: i32 },
    Wait { ms: u64 },
    /// Guide/Coach mode: show an on-screen pointer + label without touching OS mouse/keyboard.
    Point { x: i32, y: i32, label: String },
    /// Talk back to the user in text mid-task without stopping execution.
    Say { text: String },
    Ask { question: String },
    Done { summary: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionBatch {
    pub actions: Vec<Action>,
    pub coord_space: CoordSpace,
}

impl ActionBatch {
    /// Resolve normalized [0..1000] coordinates to physical screen pixels.
    pub fn to_screen_pixels(&self, screen_w: u32, screen_h: u32) -> Vec<Action> {
        let map_x = |v: i32| -> i32 {
            match self.coord_space {
                CoordSpace::Normalized1000 => {
                    ((v.clamp(0, 1000) as f64 / 1000.0) * (screen_w.saturating_sub(1) as f64))
                        .round() as i32
                }
                CoordSpace::Pixels => v.clamp(0, screen_w.saturating_sub(1) as i32),
            }
        };
        let map_y = |v: i32| -> i32 {
            match self.coord_space {
                CoordSpace::Normalized1000 => {
                    ((v.clamp(0, 1000) as f64 / 1000.0) * (screen_h.saturating_sub(1) as f64))
                        .round() as i32
                }
                CoordSpace::Pixels => v.clamp(0, screen_h.saturating_sub(1) as i32),
            }
        };

        self.actions
            .iter()
            .map(|a| match a {
                Action::Click { x, y } => Action::Click {
                    x: map_x(*x),
                    y: map_y(*y),
                },
                Action::DoubleClick { x, y } => Action::DoubleClick {
                    x: map_x(*x),
                    y: map_y(*y),
                },
                Action::RightClick { x, y } => Action::RightClick {
                    x: map_x(*x),
                    y: map_y(*y),
                },
                Action::MiddleClick { x, y } => Action::MiddleClick {
                    x: map_x(*x),
                    y: map_y(*y),
                },
                Action::Move { x, y } => Action::Move {
                    x: map_x(*x),
                    y: map_y(*y),
                },
                Action::Drag { x1, y1, x2, y2 } => Action::Drag {
                    x1: map_x(*x1),
                    y1: map_y(*y1),
                    x2: map_x(*x2),
                    y2: map_y(*y2),
                },
                Action::Point { x, y, label } => Action::Point {
                    x: map_x(*x),
                    y: map_y(*y),
                    label: label.clone(),
                },
                other => other.clone(),
            })
            .collect()
    }
}

/// System prompt for ultra-compact SAP (Skydive Action Protocol) models.
/// Designed to stay static so vLLM/SGLang RadixAttention caches 100% of prompt KV tokens.
pub const COMPACT_SAP_SYSTEM_PROMPT: &str = r#"You are OpenSkydive, a real-time desktop computer-use agent.
Coordinates are normalized 0..1000 (x left-to-right, y top-to-bottom).
Emit ONLY compact SAP commands separated by `;` on a single line. No prose, no markdown fences.
You may batch up to 4 sequential atomic actions in one line to minimize latency.

CRITICAL OBSERVE-ACT RULE:
- Act ONLY on what is currently visible in this screenshot.
- NEVER emit `done` or `say` summarizing a page in the same turn as clicking, typing a URL, pressing Enter, or scrolling — always end your batch after navigation/scrolling so you inspect the updated screenshot on the next step first!
- In browsers (Chrome/Edge), use `k ctrl+l` (or click the address bar below the tab strip) then `t "https://..."` and `k enter` to open a site, then STOP the batch so the next screenshot shows the loaded page.

Commands:
c x y               Left click
dc x y              Double click
rc x y              Right click
m x y               Move cursor
d x1 y1 x2 y2       Drag
t "text"            Type text (escape quotes as \")
k key               Press key or chord (enter, tab, esc, backspace, ctrl+l, ctrl+t, ctrl+c, alt+tab)
s dx dy             Scroll (dy < 0 scrolls down e.g. s 0 -480, dy > 0 scrolls up)
w ms                Wait ms (max 1500)
p x y "hint"        Point/annotate on screen without clicking (Guide mode)
say "message"       Reply to the user in text while continuing
ask "question"      Ask user before proceeding
done "summary"      Task completed (only AFTER seeing the final page content; never invent summaries)

Example navigation turn: c 420 240; k ctrl+l; t "https://x.com"; k enter
Dark slate boxes indicate privacy-redacted windows; never try to inspect them."#;

/// Parse model output into an ActionBatch.
/// Accepts:
/// 1. Ultra-compact SAP (`c 420 52; t "hello"; k enter`)
/// 2. JSON object or array (`{"type":"click","x":420,"y":52}`)
/// 3. UI-TARS format (`click(start_box='(420,52)')`)
pub fn parse_model_output(raw: &str) -> Result<ActionBatch> {
    let cleaned = strip_code_fences(raw).trim();
    if cleaned.is_empty() {
        bail!("empty model output");
    }

    // 1. Try JSON fallback if output begins with '{' or '['
    if cleaned.starts_with('{') || cleaned.starts_with('[') {
        if let Ok(action) = serde_json::from_str::<Action>(cleaned) {
            return Ok(ActionBatch {
                actions: vec![action],
                coord_space: CoordSpace::Normalized1000,
            });
        }
        if let Ok(actions) = serde_json::from_str::<Vec<Action>>(cleaned) {
            if !actions.is_empty() {
                return Ok(ActionBatch {
                    actions,
                    coord_space: CoordSpace::Normalized1000,
                });
            }
        }
        if let Ok(batch) = serde_json::from_str::<ActionBatch>(cleaned) {
            if !batch.actions.is_empty() {
                return Ok(batch);
            }
        }
    }

    // 2. Try UI-TARS function call style if it contains `start_box=` or `Action:`
    if cleaned.contains("start_box=") || cleaned.contains("Action:") {
        if let Ok(batch) = parse_ui_tars(cleaned) {
            return Ok(batch);
        }
    }

    // 3. Parse compact SAP line(s)
    parse_sap(cleaned)
}

fn strip_code_fences(s: &str) -> &str {
    let trimmed = s.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let rest = rest
            .split_once('\n')
            .map(|(_, body)| body)
            .unwrap_or(rest);
        rest.strip_suffix("```").unwrap_or(rest)
    } else {
        trimmed
    }
}

/// Parse ultra-compact SAP statements separated by `;` or newlines (outside quotes).
pub fn parse_sap(input: &str) -> Result<ActionBatch> {
    let mut actions = Vec::new();
    let statements = split_sap_statements(input);

    for stmt in statements {
        let stmt = stmt.trim();
        if stmt.is_empty() || stmt.starts_with('#') || stmt.starts_with("//") {
            continue;
        }
        let tokens = tokenize_sap(stmt)?;
        if tokens.is_empty() {
            continue;
        }
        let op = tokens[0].to_ascii_lowercase();
        let action = match op.as_str() {
            "c" | "click" => Action::Click {
                x: parse_i32(&tokens, 1)?,
                y: parse_i32(&tokens, 2)?,
            },
            "dc" | "double_click" | "dblclick" => Action::DoubleClick {
                x: parse_i32(&tokens, 1)?,
                y: parse_i32(&tokens, 2)?,
            },
            "rc" | "right_click" => Action::RightClick {
                x: parse_i32(&tokens, 1)?,
                y: parse_i32(&tokens, 2)?,
            },
            "mc" | "middle_click" => Action::MiddleClick {
                x: parse_i32(&tokens, 1)?,
                y: parse_i32(&tokens, 2)?,
            },
            "m" | "move" => Action::Move {
                x: parse_i32(&tokens, 1)?,
                y: parse_i32(&tokens, 2)?,
            },
            "d" | "drag" => Action::Drag {
                x1: parse_i32(&tokens, 1)?,
                y1: parse_i32(&tokens, 2)?,
                x2: parse_i32(&tokens, 3)?,
                y2: parse_i32(&tokens, 4)?,
            },
            "t" | "type" => Action::Type {
                text: tokens.get(1).cloned().unwrap_or_default(),
            },
            "k" | "key" | "hotkey" => Action::Key {
                chord: tokens
                    .get(1)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("missing key chord"))?,
            },
            "s" | "scroll" => Action::Scroll {
                dx: parse_i32(&tokens, 1)?,
                dy: parse_i32(&tokens, 2)?,
            },
            "w" | "wait" => Action::Wait {
                ms: (parse_i32(&tokens, 1)?.clamp(0, 2000)) as u64,
            },
            "p" | "point" | "guide" => Action::Point {
                x: parse_i32(&tokens, 1)?,
                y: parse_i32(&tokens, 2)?,
                label: tokens.get(3).cloned().unwrap_or_default(),
            },
            "say" | "reply" => Action::Say {
                text: tokens.get(1).cloned().unwrap_or_default(),
            },
            "ask" => Action::Ask {
                question: tokens
                    .get(1)
                    .cloned()
                    .unwrap_or_else(|| "Confirm next step?".into()),
            },
            "done" | "finish" => Action::Done {
                summary: tokens
                    .get(1)
                    .cloned()
                    .unwrap_or_else(|| "Completed".into()),
            },
            other => bail!("unknown SAP command `{other}` in statement `{stmt}`"),
        };
        actions.push(action);
    }

    if actions.is_empty() {
        bail!("no valid SAP actions found in output");
    }

    Ok(ActionBatch {
        actions,
        coord_space: CoordSpace::Normalized1000,
    })
}

fn parse_i32(tokens: &[String], idx: usize) -> Result<i32> {
    let raw = tokens
        .get(idx)
        .ok_or_else(|| anyhow::anyhow!("missing integer argument at position {idx}"))?;
    let cleaned = raw.trim_end_matches([',', ')']).trim_start_matches('(');
    cleaned
        .parse::<f64>()
        .map(|f| f.round() as i32)
        .map_err(|e| anyhow::anyhow!("invalid coordinate `{raw}`: {e}"))
}

fn split_sap_statements(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            cur.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
            continue;
        }
        if !in_quotes && (ch == ';' || ch == '\n') {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(ch);
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn tokenize_sap(stmt: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut chars = stmt.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut s = String::new();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(esc) = chars.next() {
                        match esc {
                            'n' => s.push('\n'),
                            't' => s.push('\t'),
                            '"' => s.push('"'),
                            '\\' => s.push('\\'),
                            other => s.push(other),
                        }
                    }
                } else if c == '"' {
                    closed = true;
                    break;
                } else {
                    s.push(c);
                }
            }
            if !closed {
                bail!("unterminated quoted string in SAP statement");
            }
            tokens.push(s);
        } else {
            let mut s = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                s.push(c);
                chars.next();
            }
            tokens.push(s);
        }
    }

    Ok(tokens)
}

fn parse_ui_tars(input: &str) -> Result<ActionBatch> {
    let action_part = input
        .lines()
        .find_map(|l| l.trim().strip_prefix("Action:").map(str::trim))
        .unwrap_or(input.trim());

    let extract_xy = |s: &str| -> Result<(i32, i32)> {
        let open = s.find('(').ok_or_else(|| anyhow::anyhow!("missing '('"))?;
        let rest = &s[open + 1..];
        let close = rest.find(')').ok_or_else(|| anyhow::anyhow!("missing ')'"))?;
        let inner = &rest[..close];
        let parts: Vec<&str> = inner.split([',', ' ']).filter(|p| !p.is_empty()).collect();
        if parts.len() < 2 {
            bail!("expected x,y pair in `{inner}`");
        }
        let x = parts[0].trim().parse::<f64>()?.round() as i32;
        let y = parts[1].trim().parse::<f64>()?.round() as i32;
        Ok((x, y))
    };

    if action_part.starts_with("click(") {
        let (x, y) = extract_xy(&action_part["click(".len()..])?;
        return Ok(ActionBatch {
            actions: vec![Action::Click { x, y }],
            coord_space: CoordSpace::Normalized1000,
        });
    }
    if action_part.starts_with("left_double(") {
        let (x, y) = extract_xy(&action_part["left_double(".len()..])?;
        return Ok(ActionBatch {
            actions: vec![Action::DoubleClick { x, y }],
            coord_space: CoordSpace::Normalized1000,
        });
    }
    if action_part.starts_with("right_single(") {
        let (x, y) = extract_xy(&action_part["right_single(".len()..])?;
        return Ok(ActionBatch {
            actions: vec![Action::RightClick { x, y }],
            coord_space: CoordSpace::Normalized1000,
        });
    }
    if action_part.starts_with("type(") {
        if let Some(start) = action_part.find('\'') {
            if let Some(end) = action_part.rfind('\'') {
                if end > start {
                    return Ok(ActionBatch {
                        actions: vec![Action::Type {
                            text: action_part[start + 1..end].to_string(),
                        }],
                        coord_space: CoordSpace::Normalized1000,
                    });
                }
            }
        }
    }
    if action_part.starts_with("finished(") {
        return Ok(ActionBatch {
            actions: vec![Action::Done {
                summary: "Finished".into(),
            }],
            coord_space: CoordSpace::Normalized1000,
        });
    }
    bail!("unrecognized UI-TARS action `{action_part}`")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_batched_compact_sap() {
        let raw = r#"c 420 52; t "https://github.com/openskydive"; k enter"#;
        let batch = parse_model_output(raw).unwrap();
        assert_eq!(batch.actions.len(), 3);
        assert_eq!(batch.actions[0], Action::Click { x: 420, y: 52 });
        assert_eq!(
            batch.actions[1],
            Action::Type {
                text: "https://github.com/openskydive".into()
            }
        );
        assert_eq!(
            batch.actions[2],
            Action::Key {
                chord: "enter".into()
            }
        );

        let px = batch.to_screen_pixels(1920, 1080);
        assert_eq!(px[0], Action::Click { x: 806, y: 56 });
    }

    #[test]
    fn parses_ui_tars_and_json_fallbacks() {
        let tars = "Thought: click search\nAction: click(start_box='<|box_start|>(500,250)<|box_end|>')";
        let b1 = parse_model_output(tars).unwrap();
        assert_eq!(b1.actions, vec![Action::Click { x: 500, y: 250 }]);

        let json = r#"{"type":"point","x":300,"y":400,"label":"Click Save"}"#;
        let b2 = parse_model_output(json).unwrap();
        assert_eq!(
            b2.actions,
            vec![Action::Point {
                x: 300,
                y: 400,
                label: "Click Save".into()
            }]
        );
    }
}
