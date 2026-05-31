use anyhow::Context;
use clap::{Parser, Subcommand};
use protobuf::Message;
use rusqlite::{Connection, params};
use scip::types::{Index, SymbolRole};
use std::fs;
use std::path::Path;

// // 角色位掩码常量（与 SCIP SymbolRole 枚举值严格对应）
// // 可用 debug 打印确认: println!("Def={}", SymbolRole::Definition as i32);
// const ROLE_DEFINITION: i32 = 1;
// const ROLE_REFERENCE: i32 = 2;
// const ROLE_IMPLEMENTATION: i32 = 8; // 实际值请依据你的 scip 版本，必要时从源码查证
// // 如有其他角色，按需补充

#[derive(Parser)]
struct Cli {
    #[arg(short, long, default_value = "symbols.db")]
    db: String,

    #[arg(short, long, default_value = "index.scip")]
    input: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 将 SCIP 索引转换为 SQLite 数据库
    Index,
    /// 查找定义
    Def { symbol: String },
    /// 查找引用（不包含定义）
    Refs { symbol: String },
    // /// 查找实现（接口/方法的具体实现）
    // Impls { symbol: String },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match &cli.command {
        Command::Index => {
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
        Command::Def { symbol } => {
            query_database(&cli.db, symbol, SymbolRole::Definition as i32, true)?
        }
        Command::Refs { symbol } => {
            query_database(&cli.db, symbol, SymbolRole::Definition as i32, false)?
        }
    }
    Ok(())
}

fn build_database(scip_path: &str, db_path: &str) -> anyhow::Result<()> {
    let buf =
        fs::read(scip_path).with_context(|| format!("Failed to read SCIP file '{}'", scip_path))?;

    let index = Index::parse_from_bytes(&buf).context("Failed to decode SCIP index")?;

    let conn = Connection::open(db_path).context("Failed to create SQLite database")?;

    // 性能优化
    conn.execute_batch(
        "
        PRAGMA journal_mode = OFF;
        PRAGMA synchronous = 0;
        PRAGMA cache_size = 50000;
        PRAGMA locking_mode = EXCLUSIVE;
        PRAGMA temp_store = MEMORY;
    ",
    )?;

    // 创建表，symbol_roles 直接存储位掩码
    conn.execute_batch(
        "
        CREATE TABLE occurrences (
            symbol       TEXT NOT NULL,
            file         TEXT NOT NULL,
            line         INTEGER NOT NULL,
            col          INTEGER NOT NULL,
            symbol_roles INTEGER NOT NULL
        );
        CREATE INDEX idx_symbol ON occurrences(symbol);
    ",
    )?;

    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO occurrences (symbol, file, line, col, symbol_roles) VALUES (?1, ?2, ?3, ?4, ?5)"
        )?;

        for doc in &index.documents {
            let path = &doc.relative_path;
            for occ in &doc.occurrences {
                if occ.range.len() >= 2 {
                    let sym = &occ.symbol;
                    let line = occ.range[0] + 1;
                    let col = occ.range[1] + 1;
                    let roles = occ.symbol_roles; // 直接存储原始值
                    stmt.execute(params![sym, path, line, col, roles])?;
                }
            }
        }
    }
    tx.commit()?;
    conn.execute("ANALYZE occurrences", [])?;
    Ok(())
}

fn query_database(
    db_path: &str,
    symbol: &str,
    role_mask: i32,
    check_in: bool,
) -> anyhow::Result<()> {
    if !Path::new(db_path).exists() {
        anyhow::bail!(
            "Database '{}' not found. Run 'myscip-cli index' first.",
            db_path
        );
    }

    let conn = Connection::open(db_path).context("Failed to open database")?;

    // 按位掩码筛选：必须有指定的角色位
    let sql = if check_in {
        "SELECT file, line, col FROM occurrences WHERE symbol = ?1 AND (symbol_roles & ?2) > 0"
    } else {
        "SELECT file, line, col FROM occurrences WHERE symbol = ?1 AND (symbol_roles & ?2) = 0"
    };

    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![symbol, role_mask], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i32>(1)?,
            row.get::<_, i32>(2)?,
        ))
    })?;

    let mut found = false;
    for row in rows {
        let (file, line, col) = row?;
        println!("{}:{}:{}", file, line, col);
        found = true;
    }
    if !found {
        eprintln!("Symbol '{}' not found with the requested role", symbol);
    }
    Ok(())
}
