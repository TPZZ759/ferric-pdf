//! `pdfcraft-cli mcp --compact`: the flag reaches the server, `--root` is still honoured, and plain `mcp` still lists every tool.
#![cfg(feature = "mcp")]

use std::io::Write as _;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// Run `pdfcraft-cli mcp <flags>` over an initialize request plus `requests` and return the replies to `requests`.
fn session(flags: &[&str], requests: &[Value]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferricpdf-cli"))
        .arg("mcp")
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = String::from("{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"initialize\",\"params\":{}}\n");
    for r in requests {
        input.push_str(&r.to_string());
        input.push('\n');
    }
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().lines().skip(1).map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// The `tools/list` tool names of `pdfcraft-cli mcp <flags>`.
fn listed_tools(flags: &[&str]) -> Vec<String> {
    let reply = session(flags, &[request(1, "tools/list", json!({}))]).remove(0);
    reply["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn mcp_rejects_unknown_options_before_starting_the_server() {
    for option in ["--totally-bogus-flag", "--rot", "--root=."] {
        let out = Command::new(env!("CARGO_BIN_EXE_ferricpdf-cli")).args(["mcp", option]).output().expect("run CLI");

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "mcp {option} unexpectedly succeeded");
        assert!(stderr.contains("unknown option") && stderr.contains(option), "mcp {option}: {stderr}");
        assert!(!stderr.contains("MCP server on stdio"), "server started despite invalid option: {stderr}");
    }
}

#[test]
fn compact_flag_shortens_the_tool_list() {
    let full = listed_tools(&[]);
    let compact = listed_tools(&["--compact"]);
    assert_eq!(compact.len(), pdfcraft_automation::mcp::COMPACT_CORE_TOOLS.len() + 2, "{compact:?}");
    for core in ["gui_status", "gui_open", "gui_navigate", "gui_screenshot", "gui_reload_active", "folder_search", "table_extract"] {
        assert!(compact.iter().any(|n| n == core), "compact list missing {core}: {compact:?}");
    }
    assert!(compact.iter().any(|n| n == "tool_search") && compact.iter().any(|n| n == "tool_call"));
    assert!(compact.iter().all(|n| full.contains(n) || n == "tool_search" || n == "tool_call"));
    assert!(full.len() > 100 && !full.iter().any(|n| n == "tool_search"), "{} tools", full.len());
    // The flag can sit on either side of --root.
    assert_eq!(listed_tools(&["--root", ".", "--compact"]), compact);
    assert_eq!(listed_tools(&["--compact", "--root", "."]), compact);
}

#[test]
fn install_mcp_print_and_safe_config_merge_work() {
    let out = Command::new(env!("CARGO_BIN_EXE_ferricpdf-cli")).args(["install-mcp", "--target", "print"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(printed["mcpServers"]["ferricpdf"]["command"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(printed["mcpServers"]["ferricpdf"]["args"], json!(["mcp", "--compact"]));

    // Safe merge into an existing config file preserves unrelated servers and respects --dry-run.
    let dir = std::env::temp_dir().join(format!("pdfcraft-cli-install-mcp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("mcp_config.json");
    let original = r#"{ "mcpServers": { "other": { "command": "other-bin" } } }"#;
    std::fs::write(&cfg, original).unwrap();

    let dry = Command::new(env!("CARGO_BIN_EXE_ferricpdf-cli"))
        .args(["install-mcp", "--target", "antigravity", "--config"])
        .arg(&cfg)
        .arg("--dry-run")
        .output()
        .unwrap();
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), original, "--dry-run must not modify file");

    let applied =
        Command::new(env!("CARGO_BIN_EXE_ferricpdf-cli")).args(["install-mcp", "--target", "antigravity", "--config"]).arg(&cfg).output().unwrap();
    assert!(applied.status.success(), "{}", String::from_utf8_lossy(&applied.stderr));
    let merged: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(merged["mcpServers"]["other"]["command"], "other-bin");
    assert_eq!(merged["mcpServers"]["ferricpdf"]["args"], json!(["mcp", "--compact"]));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_search_folder_extract_tables_and_batch_scan_work_end_to_end() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-cli-ai-interop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let in_dir = dir.join("in");
    let out_dir = dir.join("out");
    std::fs::create_dir_all(&in_dir).unwrap();

    // Real 1-page PDF containing a 2-column table and searchable text.
    let stream = "BT /F1 11 Tf 40 700 Td (Vendor) Tj ET\nBT /F1 11 Tf 220 700 Td (Total) Tj ET\n\
                  BT /F1 11 Tf 40 676 Td (ACME Corp) Tj ET\nBT /F1 11 Tf 220 676 Td ($99.50) Tj ET\n";
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> >> >>".to_string(),
        format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
    ];
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    let sample_pdf = in_dir.join("acme-invoice.pdf");
    std::fs::write(&sample_pdf, &pdf).unwrap();

    // 1. search-folder --json
    let search = Command::new(env!("CARGO_BIN_EXE_ferricpdf-cli"))
        .args(["search-folder"])
        .arg(&in_dir)
        .args(["acme", "--json", "--max-matches", "10"])
        .output()
        .unwrap();
    assert!(search.status.success(), "{}", String::from_utf8_lossy(&search.stderr));
    let search_json: Value = serde_json::from_slice(&search.stdout).unwrap();
    assert_eq!(search_json["matches"][0]["file_name"], "acme-invoice.pdf");
    assert_eq!(search_json["matches"][0]["page"], 1);

    // 2. extract-tables --pages 1 --format csv / markdown / json
    let csv = Command::new(env!("CARGO_BIN_EXE_ferricpdf-cli"))
        .args(["extract-tables"])
        .arg(&sample_pdf)
        .args(["--pages", "1", "--format", "csv"])
        .output()
        .unwrap();
    assert!(csv.status.success(), "{}", String::from_utf8_lossy(&csv.stderr));
    let csv_str = String::from_utf8_lossy(&csv.stdout);
    assert!(csv_str.contains("Vendor,Total\n"), "{csv_str}");
    assert!(csv_str.contains("ACME Corp,$99.50\n"), "{csv_str}");

    let md =
        Command::new(env!("CARGO_BIN_EXE_ferricpdf-cli")).args(["extract-tables"]).arg(&sample_pdf).args(["--format", "markdown"]).output().unwrap();
    assert!(md.status.success(), "{}", String::from_utf8_lossy(&md.stderr));
    assert!(String::from_utf8_lossy(&md.stdout).contains("| ACME Corp | $99.50 |"));

    // 3. batch-scan --bw --deskew --json (headless without requiring external OCR model downloads)
    let batch = Command::new(env!("CARGO_BIN_EXE_ferricpdf-cli"))
        .args(["batch-scan"])
        .arg(&in_dir)
        .arg(&out_dir)
        .args(["--bw", "--deskew", "--json"])
        .output()
        .unwrap();
    assert!(batch.status.success(), "{}", String::from_utf8_lossy(&batch.stderr));
    let batch_json: Value = serde_json::from_slice(&batch.stdout).unwrap();
    assert_eq!(batch_json["succeeded"], 1);
    assert_eq!(batch_json["failed"], 0);
    assert!(out_dir.join("acme-invoice.pdf").is_file());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compact_flag_keeps_the_root() {
    let root = std::env::temp_dir().join(format!("pdfcraft-cli-compact-root-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let outside = std::env::temp_dir().join(format!("pdfcraft-cli-compact-outside-{}.pdf", std::process::id()));
    let outside = outside.to_string_lossy().into_owned();
    let root_arg = root.to_string_lossy().into_owned();
    let open_outside =
        request(1, "tools/call", json!({ "name": "tool_call", "arguments": { "name": "doc_open", "arguments": { "path": outside } } }));
    let text = |reply: &Value| reply["result"]["content"][0]["text"].as_str().unwrap_or_default().to_string();

    // With the root, in either flag order, a path outside it is refused with the root's own message.
    for flags in [vec!["--root", root_arg.as_str(), "--compact"], vec!["--compact", "--root", root_arg.as_str()]] {
        let reply = session(&flags, std::slice::from_ref(&open_outside)).remove(0);
        assert_eq!(reply["result"]["isError"], true, "{flags:?}: {reply}");
        assert!(text(&reply).contains("is outside the allowed directory"), "{flags:?}: {}", text(&reply));
    }
    // Without a root the same call gets past that check (the file does not exist, so it fails for that reason instead).
    let reply = session(&["--compact"], std::slice::from_ref(&open_outside)).remove(0);
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert!(!text(&reply).contains("is outside the allowed directory"), "{}", text(&reply));
    let _ = std::fs::remove_dir_all(&root);
}
