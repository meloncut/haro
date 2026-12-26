use anyhow::{Result, ensure};
use std::path::Path;
use wecom_core::{Store, TrustTier, catalog::CatalogQuery};
fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let path = Path::new(args.get(1).expect("请传入用于演练的数据库副本"));
    ensure!(
        path.file_name().and_then(|s| s.to_str()) != Some("state.db"),
        "演练命令只接受明确命名的副本，禁止直接运行库"
    );
    let store = Store::open(path)?;
    let indexed = store.catalog_index_resources()?;
    println!(
        "{}",
        serde_json::json!({"backfill":store.catalog_backfill()?,"indexed_resources":indexed,"board":store.catalog_board(TrustTier::Owner,&CatalogQuery{include_archived:true,..Default::default()})?})
    );
    Ok(())
}
