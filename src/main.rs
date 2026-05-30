use anyhow::Context;
use clap::{Parser, Subcommand};
use protobuf::Message;
use rusqlite::{Connection, params};
use scip::types::{Index, SymbolRole};
use std::fs;
use std::path::Path;

// CLI 顶层参数
#[derive(Parser)]
struct Cli {
    /// 数据库文件路径（当查询时使用）
    #[arg(short, long, default_value = "symbols.db")]
    db: String,

    /// 要操作的 scip 索引文件（仅 index 子命令需要）
    #[arg(short, long, default_value = "index.scip")]
    input: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 将 SCIP 索引转换为 SQLite 数据库（只需运行一次）
    Index,
    /// 查找定义
    Def { symbol: String },
    /// 查找引用
    Refs { symbol: String },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match &cli.command {
        Command::Index => {
            // 检查输出数据库是否已存在，避免意外覆盖
            if Path::new(&cli.db).exists() {
                eprintln!(
                    "Database '{}' already exists. Delete it first if you want to rebuild.",
                    cli.db
                );
                return Ok(());
            }
            build_database(&cli.input, &cli.db)?;
            println!("Database '{}' created successfully.", cli.db);
        }
        Command::Def { symbol } => query_database(&cli.db, symbol, true)?,
        Command::Refs { symbol } => query_database(&cli.db, symbol, false)?,
    }
    Ok(())
}

/// 将 SCIP 索引文件一次性转换为 SQLite 数据库。
/// 虽然这里仍会将整个 index 解码到内存，但只会保留一份，并且建库过程是流式插入，
/// 之后查询不再需要这个内存。
fn build_database(scip_path: &str, db_path: &str) -> anyhow::Result<()> {
    let buf =
        fs::read(scip_path).with_context(|| format!("Failed to read SCIP file '{}'", scip_path))?;

    // 解码（900MB 文件解码后内存占用 3-4GB，仅此一次）
    let index = Index::parse_from_bytes(&buf).context("Failed to decode SCIP index")?;

    // 建立数据库
    let conn = Connection::open(db_path).context("Failed to create SQLite database")?;

    // 性能优化 pragmas（非持久化场景使用）
    conn.execute_batch(
        "
        PRAGMA journal_mode = OFF;
        PRAGMA synchronous = 0;
        PRAGMA cache_size = 50000;
        PRAGMA locking_mode = EXCLUSIVE;
        PRAGMA temp_store = MEMORY;
    ",
    )?;

    // 创建表
    conn.execute_batch(
        "
        CREATE TABLE occurrences (
            symbol TEXT NOT NULL,
            file    TEXT NOT NULL,
            line    INTEGER NOT NULL,
            col     INTEGER NOT NULL,
            is_def  INTEGER NOT NULL  -- 1: definition, 0: reference
        );
        CREATE INDEX idx_symbol ON occurrences(symbol);
    ",
    )?;

    // 批量插入（使用事务极大提高速度）
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO occurrences (symbol, file, line, col, is_def) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;

        for doc in &index.documents {
            let path = &doc.relative_path;
            for occ in &doc.occurrences {
                if occ.range.len() >= 2 {
                    let sym = &occ.symbol;
                    let line = occ.range[0] + 1; // 转为 1-based
                    let col = occ.range[1] + 1;
                    let is_def = if (occ.symbol_roles & (SymbolRole::Definition as i32)) != 0 {
                        1
                    } else {
                        0
                    };
                    stmt.execute(params![sym, path, line, col, is_def])?;
                }
            }
        }
    }
    tx.commit()?;
    // 分析统计信息以优化查询计划
    conn.execute("ANALYZE occurrences", [])?;
    Ok(())
}

/// 从 SQLite 查询符号的定义或引用
fn query_database(db_path: &str, symbol: &str, is_def_mode: bool) -> anyhow::Result<()> {
    if !Path::new(db_path).exists() {
        anyhow::bail!(
            "Database '{}' not found. Run 'myscip-cli index' first.",
            db_path
        );
    }

    let conn = Connection::open(db_path).context("Failed to open database")?;

    // 简洁查询
    let sql = if is_def_mode {
        "SELECT file, line, col FROM occurrences WHERE symbol = ?1 AND is_def = 1"
    } else {
        "SELECT file, line, col FROM occurrences WHERE symbol = ?1 AND is_def = 0"
    };

    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![symbol], |row| {
        let file: String = row.get(0)?;
        let line: i32 = row.get(1)?;
        let col: i32 = row.get(2)?;
        Ok((file, line, col))
    })?;

    let mut found = false;
    for row in rows {
        let (file, line, col) = row?;
        println!("{}:{}:{}", file, line, col);
        found = true;
    }
    if !found {
        eprintln!("Symbol '{}' not found", symbol);
    }
    Ok(())
}
