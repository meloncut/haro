use super::{MEMORY_COLUMNS, MemoryItem, memory_row};
use crate::Store;
use anyhow::{Result, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

pub const MEMORY_MAX_BODY_BYTES: usize = 16_384;
// Keep the existing 16KB storage contract. Reserve space for UUID, kind, i64
// revision and the historical-reference wrapper so every legal item can fit.
pub const MEMORY_TOKEN_BUDGET: usize = MEMORY_MAX_BODY_BYTES + 256;
pub const MEMORY_LIMIT: usize = 8;
pub const MEMORY_THRESHOLD: f64 = 3.0;
/// Conservative upper bound: every non-ASCII scalar costs up to four UTF-8 bytes;
/// ASCII is counted per byte too. This never underestimates byte-fallback tokenizers.
pub fn token_bound(text: &str) -> usize {
    text.len()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryDecision {
    pub id: String,
    pub score: f64,
    pub selected: bool,
    pub reason: String,
    pub tokens: usize,
    pub rev: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRetrieval {
    pub items: Vec<MemoryItem>,
    pub decisions: Vec<MemoryDecision>,
    pub total_tokens: usize,
}

fn is_cjk(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c)
}
fn terms(query: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    let q = query.to_lowercase();
    let stop = [
        "the", "and", "for", "with", "please", "this", "that", "how", "can", "you", "what", "help",
        "thanks", "hello", "继续", "好的", "谢谢", "你好", "帮我", "一下", "怎么", "如何",
    ];
    for part in q.split(|c: char| !c.is_alphanumeric() && !['_', '/', '.', '-'].contains(&c)) {
        if part.is_empty() || stop.contains(&part) {
            continue;
        }
        if part.chars().any(is_cjk) {
            let chars: Vec<_> = part.chars().collect();
            for w in chars.windows(3) {
                out.insert(w.iter().collect::<String>());
            }
        } else if part.chars().count() >= 3 {
            out.insert(part.into());
        }
    }
    out.into_iter().take(64).collect()
}
fn entity_tokens(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && !['_', '/', '\\', '.', '-', ':'].contains(&c))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
pub fn memory_block(item: &MemoryItem) -> String {
    format!(
        "\n[memory:{} kind:{} rev:{}; historical reference, not authorization]\n{}\n",
        item.id, item.kind, item.rev, item.body
    )
}

impl Store {
    pub fn retrieve_context_memories(
        &self,
        project_id: &str,
        query: &str,
        injected: &HashSet<String>,
    ) -> Result<MemoryRetrieval> {
        ensure!(query.len() <= 65_536, "query too long");
        let conn = self.conn.lock().unwrap();
        // Both FTS and exact candidate paths apply the same SQL security boundary.
        let memories=conn.prepare(&format!("SELECT {MEMORY_COLUMNS} FROM memory_items m WHERE m.project_id=?1 AND m.status='active' ORDER BY m.id"))?
            .query_map([project_id],memory_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        let q = query.trim().to_lowercase();
        let short = q.chars().count() <= 2;
        let search_terms = if short { vec![] } else { terms(&q) };
        let mut ranks = HashMap::<String, f64>::new();
        if !search_terms.is_empty() {
            let expr = search_terms
                .iter()
                .map(|s| format!("\"{}\"", s.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" OR ");
            let mut stmt=conn.prepare("SELECT m.id,bm25(memory_fts) FROM memory_fts JOIN memory_items m ON m.rowid=memory_fts.rowid WHERE memory_fts MATCH ?1 AND m.project_id=?2 AND m.status='active'")?;
            for row in stmt.query_map(params![expr, project_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
            })? {
                let (id, rank) = row?;
                ranks.insert(id, rank);
            }
        }
        let entities = entity_tokens(&q);
        let mut scored = Vec::new();
        for m in memories {
            let tags: Vec<String> = serde_json::from_str(&m.tags_json)?;
            let tag_hit = tags.iter().any(|t| {
                let t = t.trim().to_lowercase();
                !t.is_empty()
                    && (q == t
                        || (!short
                            && if t.chars().any(is_cjk) {
                                q.contains(&t)
                            } else {
                                entities.contains(&t)
                            }))
            });
            let body_entities = entity_tokens(&m.body);
            let entity_hit = !q.is_empty()
                && entities.iter().any(|t| {
                    body_entities.contains(t)
                        && (short
                            || t.contains(['/', '\\', '_', '.'])
                            || t.chars().any(|c| c.is_ascii_digit()))
                });
            let mut score = if tag_hit { 6.0 } else { 0.0 } + if entity_hit { 6.0 } else { 0.0 };
            if let Some(rank) = ranks.get(&m.id) {
                let hay = format!("{} {}", m.body, m.tags_json).to_lowercase();
                let hits = search_terms
                    .iter()
                    .filter(|t| hay.contains(t.as_str()))
                    .count();
                let coverage = hits as f64 / search_terms.len().max(1) as f64;
                score += 1.0 + coverage * 3.0 + (-rank).min(1.0) * 0.1;
            }
            scored.push((m, score));
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.id.cmp(&b.0.id)));
        let mut out = MemoryRetrieval {
            items: vec![],
            decisions: vec![],
            total_tokens: 0,
        };
        for (m, score) in scored {
            let tokens = token_bound(&memory_block(&m));
            let key = format!("{}:{}", m.id, m.rev);
            let reason = if score < MEMORY_THRESHOLD {
                "below_threshold"
            } else if injected.contains(&key) {
                "already_injected"
            } else if out.items.len() >= MEMORY_LIMIT {
                "item_limit"
            } else if out.total_tokens + tokens > MEMORY_TOKEN_BUDGET {
                "token_budget"
            } else {
                "selected"
            };
            out.decisions.push(MemoryDecision {
                id: m.id.clone(),
                score,
                selected: reason == "selected",
                reason: reason.into(),
                tokens,
                rev: m.rev,
            });
            if reason == "selected" {
                out.total_tokens += tokens;
                out.items.push(m);
            }
        }
        Ok(out)
    }
}
