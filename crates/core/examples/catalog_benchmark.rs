use std::{path::Path, time::Instant};
use wecom_core::{Store, TrustTier, catalog::CatalogQuery};
fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("请传基准测试副本");
    anyhow::ensure!(path.contains("benchmark"), "只允许基准测试副本");
    let store = Store::open(Path::new(&path))?;
    let mut board = Vec::new();
    let mut timeline = Vec::new();
    for _ in 0..40 {
        let start = Instant::now();
        store.catalog_board(TrustTier::Owner, &CatalogQuery::default())?;
        board.push(start.elapsed().as_micros());
        let start = Instant::now();
        store.epic_timeline(TrustTier::Owner, "epic-visual-board", true, "", None, 50)?;
        timeline.push(start.elapsed().as_micros());
    }
    board.sort();
    timeline.sort();
    println!(
        "{}",
        serde_json::json!({"runs":40,"board_p95_ms":board[37] as f64/1000.,"timeline_p95_ms":timeline[37]as f64/1000.,"scope":"核心查询实测，不含HTTP、浏览器或正常消息并发；不能代替完整性能验收"})
    );
    Ok(())
}
