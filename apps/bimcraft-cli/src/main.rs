//! `bimcraft-cli`: BIMCraft from the command line. Scripts, conversion, and an MCP server for
//! agents, all through the same commands.

mod mcp;
mod pyaddins;
mod revit;
mod revit_details;
mod revit_drawings;
mod revit_formulas;
mod revit_import;
mod revit_layout;
mod revit_links;
mod revit_model_views;
mod revit_paper;
mod revit_reference;
mod revit_semantics;
mod revit_sheets;
mod window;

use std::io::Write;
use std::process::ExitCode;

use bimcraft_core::cad::DwgReader;
use bimcraft_core::engine::Session;
use bimcraft_core::sample::SAMPLE;
use bimcraft_plugin::{Level, Plugins};
use bimcraft_pyaddins::skill;
use serde_json::{Value, json};

const USAGE: &str = "USAGE:
  bimcraft-cli run [FILE] [--sample | --highrise] [--cmd 'ID {json}']… [--script FILE]… [--save PATH]…
      Open FILE (a .bimc project or an earlier .bimcraft, or an .ifc or Revit .rvt file to import) or start empty, then in order: build the sample house, run
      commands and scripts (one `ID {json}` per line), save. --save writes by extension:
      .bimc (the project; .bimt a template, which open starts a new project from), .ifc (IFC4), .glb (the 3D view's scene as glTF), .svg or .png (the lowest level's plan).
      Scripts may name a line `@name = ID {json}`; later values use `@name`, `$last`, `$-2` or a field such as `@walls.ids.0`.
      --highrise builds an original 20-storey performance sample (about 10,000 elements).
      --revit-reference FILE attaches a Revit API export for the open project's exact source revision.
      --revit-drawings makes verified Revit legend vectors editable on sheets and applies verified plan line styles.
      --revit-detail-reference FILE recovers editable curves from a Revit API export for missing detail lines.
      --revit-sheet-reference FILE imports Revit sheets and legend annotations from a sheet reference export.
      --revit-project-semantics FILE imports live sheet lists and named 3D views, and retains source family formulas.
      --revit-link-reference FILE places explicitly bound BIMCraft companion models at their Revit link transforms.
      --revit-legend-layout FILE places raster images from a Revit legend export on its BIMCraft sheet.
  bimcraft-cli import-revit IN.rvt REFERENCES.json OUT.bimc
                                 import one RVT revision together with the exports listed in REFERENCES.json
  bimcraft-cli info FILE         levels, element counts, types and warnings of a project or an IFC file; of a Revit .rvt or
                                 .rfa file, its release, last save, levels and element counts by category
  bimcraft-cli source FILE       captured Revit source identities, relationships and geometry
  bimcraft-cli source PROJECT --formulas TYPE_ID [INPUTS_JSON]
                                 evaluate retained family formulas with explicit inputs in BIMCraft units
  bimcraft-cli info FILE --partition STREAM
                                 inspect a Revit partition's gzip members with bounded memory
  bimcraft-cli convert IN OUT    a project, an IFC file or a Revit .rvt file to .ifc, .glb, .svg, .png or .bimc
  bimcraft-cli commands          every command and its parameters
  bimcraft-cli mcp [--read-only] [FILE | --connect [PORT]]
                                 an MCP server on stdio, for agents: on a headless project of its own (FILE, opened first, or an
                                 empty one), or with --connect on the project open in a window whose control port is open
                                 (`bimcraft --control PORT` or File > Settings > Agents; without PORT, the last one). With
                                 --read-only the agent may read the project, never change it or write over its file
  bimcraft-cli skill install [DIR]
                                 the skill agents follow to write PyAddins, for Claude Code (~/.claude/skills) and Codex
                                 (~/.agents/skills), or under DIR; then how to give each the MCP server
  bimcraft-cli skill             the skill itself
  bimcraft-cli --version         the release";

fn print(out: &mut impl Write, v: &Value) -> Result<(), String> {
    writeln!(out, "{v}").map_err(|e| format!("stdout: {e}"))
}

fn print_pretty(out: &mut impl Write, v: &Value) -> Result<(), String> {
    writeln!(out, "{}", serde_json::to_string_pretty(v).unwrap_or_default()).map_err(|e| format!("stdout: {e}"))
}

/// What a plugin log line says its level is, for the command line.
fn level_name(level: Level) -> &'static str {
    match level {
        Level::Info => "info",
        Level::Warning => "warning",
        Level::Error => "error",
    }
}

/// Reads the plugin folder into `session`, and says what became of each plugin on stderr: the command line and
/// the MCP server have no plugin window to show it in. A missing folder is quiet.
pub(crate) fn load_plugins(session: &mut Session) -> Plugins {
    let plugins = bimcraft_plugin::load();
    plugins.register(session);
    for e in plugins.log() {
        eprintln!("bimcraft: plugin `{}` {}: {}", e.plugin, level_name(e.level), e.text);
    }
    plugins
}

/// Says the log lines added since `seen`, and remembers how many there are.
pub(crate) fn note_plugins(plugins: &Plugins, seen: &mut usize) {
    let entries = plugins.log();
    for e in entries.iter().skip(*seen) {
        eprintln!("bimcraft: plugin `{}` {}: {}", e.plugin, level_name(e.level), e.text);
    }
    *seen = entries.len();
}

fn cli(args: &[String], out: &mut impl Write) -> Result<(), String> {
    let mut s = Session::new();
    s.dwg = dwg_reader();
    dwg_writer(&mut s);
    let plugins = load_plugins(&mut s);
    let mut seen = plugins.log().len();
    match args {
        [cmd, rest @ ..] if cmd == "run" => {
            let mut rest = rest.iter();
            while let Some(arg) = rest.next() {
                let mut value = || rest.next().ok_or_else(|| format!("{arg} needs a value\n\n{USAGE}"));
                let results = match arg.as_str() {
                    "--sample" => s.script(SAMPLE).map(|_| Vec::new())?,
                    "--highrise" => vec![s.execute("highrise", &json!({}))?],
                    "--cmd" => s.script(value()?)?,
                    "--script" => {
                        let path = value()?;
                        s.script(&std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?)?
                    }
                    "--revit-reference" => vec![revit_reference::attach(&mut s, value()?)?],
                    "--revit-drawings" => vec![revit_drawings::present(&mut s)?],
                    "--revit-detail-reference" => vec![revit_details::attach(&mut s, value()?)?],
                    "--revit-sheet-reference" => vec![revit_sheets::attach(&mut s, value()?)?],
                    "--revit-project-semantics" => vec![revit_semantics::attach(&mut s, value()?)?],
                    "--revit-link-reference" => vec![revit_links::attach(&mut s, value()?)?],
                    "--revit-legend-layout" => vec![revit_layout::attach(&mut s, value()?)?],
                    "--save" => vec![s.execute("save", &json!({ "path": value()? }))?],
                    flag if flag.starts_with("--") => return Err(format!("unknown option `{flag}`\n\n{USAGE}")),
                    file if revit::is_revit(file) => vec![revit::open(&mut s, file)?],
                    file => vec![s.execute("open", &json!({ "path": file }))?],
                };
                for r in results.iter().filter(|r| !r.is_null()) {
                    print(out, r)?;
                }
                note_plugins(&plugins, &mut seen);
            }
            Ok(())
        }
        [cmd, input, manifest, output] if cmd == "import-revit" => print_pretty(out, &revit_import::run(&mut s, input, manifest, output)?),
        [cmd, file] if cmd == "info" && revit::is_revit(file) => print_pretty(out, &revit::info(file)?),
        [cmd, file, flag, stream] if cmd == "info" && flag == "--partition" && revit::is_revit(file) => {
            print_pretty(out, &revit::partition_info(file, stream)?)
        }
        [cmd, file, flag] if cmd == "info" && revit::is_revit(file) && (flag == "--elements-detail" || flag == "--json") => {
            print_pretty(out, &revit::info_with_options(file, true)?)
        }
        [cmd, file] if cmd == "info" => {
            s.execute("open", &json!({ "path": file }))?;
            print_pretty(out, &s.execute("inspect", &json!({}))?)
        }
        [cmd, file, flag, type_id, input @ ..] if cmd == "source" && flag == "--formulas" && input.len() <= 1 => {
            let type_id = type_id.parse::<u32>().map_err(|why| format!("invalid Revit type ID: {why}"))?;
            let values = input
                .first()
                .map(|values| serde_json::from_str(values).map_err(|why| format!("formula inputs must be named numbers: {why}")))
                .transpose()?
                .unwrap_or_default();
            s.execute("open", &json!({"path": file}))?;
            print_pretty(out, &revit_formulas::evaluate(&s.model, type_id, &values)?)
        }
        [cmd, file] if cmd == "source" => {
            if revit::is_revit(file) {
                revit::open(&mut s, file)?;
            } else {
                s.execute("open", &json!({ "path": file }))?;
            }
            let source = s.model.revit_source.as_deref().ok_or("this project has no Revit source data")?;
            serde_json::to_writer_pretty(&mut *out, source).map_err(|e| format!("stdout: {e}"))?;
            writeln!(out).map_err(|e| format!("stdout: {e}"))
        }
        [cmd, from, to] if cmd == "convert" => {
            if revit::is_revit(from) {
                revit::open(&mut s, from)?;
            } else {
                s.execute("open", &json!({ "path": from }))?;
            }
            print(out, &s.execute("save", &json!({ "path": to }))?)
        }
        [cmd] if cmd == "commands" => {
            let list = s.catalog();
            note_plugins(&plugins, &mut seen);
            print_pretty(out, &list)
        }
        [cmd] if cmd == "skill" => write!(out, "{}", skill::SKILL).map_err(|e| format!("stdout: {e}")),
        [cmd, sub, dir @ ..] if cmd == "skill" && sub == "install" && dir.len() <= 1 => {
            let home = match dir {
                [d] => std::path::PathBuf::from(d),
                _ => skill::home().ok_or("no home folder: give the folder to install under")?,
            };
            let line = |out: &mut dyn Write, text: String| writeln!(out, "{text}").map_err(|e| format!("stdout: {e}"));
            for (agent, file) in skill::install(&home)? {
                line(out, format!("{agent}: {}", file.display()))?;
            }
            line(
                out,
                "\nGive the agent BIMCraft's tools (--connect: the project open in the window, started with `bimcraft --control 0`):"
                    .into(),
            )?;
            for c in skill::mcp_commands(&skill::cli_beside()) {
                line(out, format!("  {c}"))?;
            }
            Ok(())
        }
        [flag] if flag == "--version" || flag == "-V" => {
            writeln!(out, "bimcraft-cli {}", env!("CARGO_PKG_VERSION")).map_err(|e| format!("stdout: {e}"))
        }
        _ => Err(USAGE.into()),
    }
}

/// What follows `mcp`.
#[derive(Debug, Default, PartialEq)]
struct McpArgs {
    /// `--connect`, with a port or without: none inside is a window, whichever the bridge file names.
    connect: Option<Option<u16>>,
    /// `--read-only`: the agent may read the project and never change it.
    read_only: bool,
    /// The project a headless server opens before it answers.
    file: Option<String>,
}

const MCP_USAGE: &str = "usage: bimcraft-cli mcp [--read-only] [FILE | --connect [PORT]]";

fn mcp_args(args: &[String]) -> Result<McpArgs, String> {
    let mut a = McpArgs::default();
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--read-only" => a.read_only = true,
            "--connect" if a.connect.is_none() => {
                let port = rest.next_if(|p| !p.starts_with("--"));
                a.connect = Some(port.map(|p| p.parse().map_err(|_| format!("`{p}` is not a port: a number up to 65535"))).transpose()?);
            }
            flag if flag.starts_with('-') => return Err(format!("`{flag}`: {MCP_USAGE}")),
            file if a.file.is_none() => a.file = Some(file.to_string()),
            _ => return Err(MCP_USAGE.into()),
        }
    }
    if a.connect.is_some() && a.file.is_some() {
        return Err(format!("a window has its own project: --connect takes no FILE ({MCP_USAGE})"));
    }
    Ok(a)
}

/// The MCP server `args` asks for: attached to a window, or on a session of its own with its file open, and read-only when asked.
fn mcp_server(args: McpArgs) -> Result<mcp::Server, String> {
    let mut server = match args.connect {
        Some(port) => mcp::Server::attached(window::Window::connect(port)?),
        None => mcp::Server::new(),
    };
    if let Some(file) = &args.file {
        server.open(file)?;
    }
    if args.read_only {
        server.read_only();
    }
    Ok(server)
}

/// The DWG reader a session is given: `bimcraft-dwg`'s, which reads a drawing in a child process of this program, behind the
/// `dwg` feature. A build without it hands none, and a DWG says to save it as DXF.
#[cfg(feature = "dwg")]
fn dwg_reader() -> Option<DwgReader> {
    bimcraft_dwg::reader()
}

#[cfg(not(feature = "dwg"))]
fn dwg_reader() -> Option<DwgReader> {
    None
}

/// The DWG writer a session's exports are given: `bimcraft-dwg`'s, which writes a drawing in a child process of this program,
/// behind the `dwg` feature. A build without it leaves DWG listed as planned.
#[cfg(feature = "dwg")]
pub(crate) fn dwg_writer(session: &mut Session) {
    if let Some(w) = bimcraft_dwg::writer() {
        session.exports.register(w);
    }
}

#[cfg(not(feature = "dwg"))]
pub(crate) fn dwg_writer(_: &mut Session) {}

/// What this program does when it's started as the child that reads a DWG (`bimcraft_dwg::CHILD_ARG`): none when it isn't.
#[cfg(feature = "dwg")]
fn dwg_child(args: &[String]) -> Option<ExitCode> {
    bimcraft_dwg::child_main(args)
}

#[cfg(not(feature = "dwg"))]
fn dwg_child(_: &[String]) -> Option<ExitCode> {
    None
}

/// Counts what this program allocates, so a file being read is held to the memory the machine has free (the core's `memory.rs`).
#[global_allocator]
static ALLOC: cap::Cap<std::alloc::System> = cap::Cap::new(std::alloc::System, usize::MAX);

/// What the core measures a file being read by: what this program has allocated, and what the machine has free (less, where a
/// container holds it to less).
fn meter() -> bimcraft_core::memory::Meter {
    bimcraft_core::memory::Meter { used: || ALLOC.allocated(), free: free_memory }
}

fn free_memory() -> Option<u64> {
    let mut s = sysinfo::System::new().ok()?;
    s.refresh_memory();
    let free = s.cgroup_limits().map_or(s.available_memory(), |c| c.free_memory.min(s.available_memory()));
    (free > 0).then_some(free)
}

fn main() -> ExitCode {
    bimcraft_core::memory::install(meter());
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = dwg_child(&args) {
        return code;
    }
    if args.first().is_some_and(|a| a == "mcp") {
        let mut server = match mcp_args(&args[1..]).and_then(mcp_server) {
            Ok(server) => server,
            Err(e) => {
                eprintln!("bimcraft-cli mcp: {e}");
                return ExitCode::FAILURE;
            }
        };
        return match server.serve(std::io::stdin().lock(), std::io::stdout().lock()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("bimcraft-cli mcp: {e}");
                ExitCode::FAILURE
            }
        };
    }
    match cli(&args, &mut std::io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn cli_out(args: &[&str]) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut out = Vec::new();
        cli(&args, &mut out).map(|()| String::from_utf8(out).unwrap())
    }

    #[test]
    fn skill_install_writes_the_skill_for_both_agents_and_says_how_to_connect_them() {
        let home = tempfile::tempdir().unwrap();
        let out = cli_out(&["skill", "install", &home.path().display().to_string()]).unwrap();
        assert!(skill::installed(home.path()), "{out}");
        assert!(out.contains("Claude Code: ") && out.contains("Codex: "), "{out}");
        assert!(out.contains("claude mcp add bimcraft -- ") && out.contains("codex mcp add bimcraft -- "), "{out}");
        assert_eq!(cli_out(&["skill"]).unwrap(), skill::SKILL);
        assert!(cli_out(&["skill", "uninstall"]).is_err());
    }

    #[test]
    fn mcp_is_headless_on_a_file_or_none_or_connects_to_a_window_and_may_only_read_either() {
        let args = |text: &str| text.split_whitespace().map(String::from).collect::<Vec<_>>();
        let mcp = |connect, read_only, file: Option<&str>| Ok(McpArgs { connect, read_only, file: file.map(String::from) });
        assert_eq!(mcp_args(&args("")), mcp(None, false, None));
        assert_eq!(mcp_args(&args("--connect")), mcp(Some(None), false, None));
        assert_eq!(mcp_args(&args("--connect 7000")), mcp(Some(Some(7000)), false, None));
        assert_eq!(mcp_args(&args("--read-only house.bimcraft")), mcp(None, true, Some("house.bimcraft")));
        assert_eq!(mcp_args(&args("house.ifc --read-only")), mcp(None, true, Some("house.ifc")));
        assert_eq!(mcp_args(&args("--connect --read-only")), mcp(Some(None), true, None));
        assert_eq!(mcp_args(&args("--read-only --connect 7000")), mcp(Some(Some(7000)), true, None));
        for bad in ["--connect x", "--connect 70000", "--connect 1 2", "--attach", "a.bimcraft b.bimcraft", "--connect 7000 --connect"] {
            assert!(mcp_args(&args(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_read_only_mcp_server_starts_on_the_file_it_is_given_and_a_file_that_is_not_there_stops_it() {
        let dir = std::env::temp_dir().join(format!("bimcraft-cli-mcp-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("house.bimcraft");
        let mut s = Session::new();
        s.execute("wall", &json!({"points": [[0, 0], [4000, 0]]})).unwrap();
        s.execute("save", &json!({"path": file})).unwrap();
        let given = McpArgs { connect: None, read_only: true, file: Some(file.to_string_lossy().into_owned()) };
        let mut server = mcp_server(given).unwrap();
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "inspect_model", "arguments": {}}});
        let reply: Value = serde_json::from_str(&server.handle_line(&line.to_string()).unwrap()).unwrap();
        assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("\"wall\": 1"), "{reply}");
        let missing = McpArgs { connect: None, read_only: true, file: Some(dir.join("gone.bimcraft").to_string_lossy().into_owned()) };
        assert!(mcp_server(missing).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn script_result_references_create_save_and_reopen_a_hosted_door() {
        let base = std::env::temp_dir().join(format!("bimcraft-cli-script-references-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let script = base.join("references.txt");
        let project = base.join("references.bimcraft");
        std::fs::write(
            &script,
            r#"@walls = wall {"points":[[0,0],[8000,0],[8000,6000]]}
door {"wall":"@walls.ids.1","offset":3000}
modify {"id":"$last","mark":"Entry"}"#,
        )
        .unwrap();
        let out = cli_out(&["run", "--script", &script.to_string_lossy(), "--save", &project.to_string_lossy()]).unwrap();
        let results: Vec<Value> = out.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let host = results[0]["ids"][1].as_u64().unwrap();
        let query = cli_out(&["run", &project.to_string_lossy(), "--cmd", "elements {\"category\":\"doors\"}"]).unwrap();
        let doors: Value = serde_json::from_str(query.lines().last().unwrap()).unwrap();
        assert_eq!(doors["count"], 1);
        assert_eq!(doors["elements"][0]["mark"], "Entry");
        let mut reopened = Session::new();
        reopened.execute("open", &json!({"path":project})).unwrap();
        let guid: bimcraft_core::model::Guid = serde_json::from_value(doors["elements"][0]["host"].clone()).unwrap();
        assert!(reopened.model.same(guid, host), "the saved door still belongs to the referenced wall");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn run_builds_the_sample_and_saves_each_format() {
        let base = std::env::temp_dir().join(format!("bimcraft-cli-{}", std::process::id()));
        let path = |ext: &str| base.with_extension(ext).to_string_lossy().into_owned();
        let (project, old, ifc, png, svg) = (path("bimc"), path("bimcraft"), path("ifc"), path("png"), path("svg"));
        let roof = r#"level {"elevation": 3200, "name": "Roof"}"#;
        let out = cli_out(&["run", "--sample", "--cmd", roof, "--save", &project, "--save", &old, "--save", &ifc, "--save", &png]).unwrap();
        assert!(out.contains("\"Roof\""), "{out}");
        assert!(std::fs::read(&png).unwrap().starts_with(b"\x89PNG"));
        assert!(std::fs::read_to_string(&ifc).unwrap().contains("IFCWALL("));
        let info: Value = serde_json::from_str(&cli_out(&["info", &project]).unwrap()).unwrap();
        assert_eq!(info["counts"]["room"], 4);
        assert_eq!(info["levels"][2]["name"], "Roof", "levels sort by elevation");
        // The .bimcraft of earlier versions is the same file under its old name, and still opens.
        assert_eq!(std::fs::read(&old).unwrap(), std::fs::read(&project).unwrap());
        assert_eq!(serde_json::from_str::<Value>(&cli_out(&["info", &old]).unwrap()).unwrap()["counts"], info["counts"]);
        cli_out(&["convert", &old, &svg]).unwrap();
        assert!(std::fs::read_to_string(&svg).unwrap().starts_with("<svg"));
        for p in [project, old, ifc, png, svg] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn highrise_option_builds_the_shareable_performance_fixture() {
        let out = cli_out(&["run", "--highrise", "--cmd", "inspect {}"]).unwrap();
        let reply: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
        assert_eq!(reply["storeys"], 20);
        assert_eq!(reply["elements"], 9521);
        let info: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        assert_eq!(info["counts"]["level"], 21);
        assert_eq!(info["counts"]["beam"], 2200);
    }

    #[test]
    fn bad_usage_and_failing_commands_are_errors() {
        assert!(cli_out(&[]).unwrap_err().contains("USAGE"));
        assert!(cli_out(&["run", "--frobnicate"]).unwrap_err().contains("--frobnicate"));
        assert!(cli_out(&["run", "--save"]).unwrap_err().contains("needs"));
        assert!(cli_out(&["run", "--cmd", r#"door {"at": [0, 0]}"#]).unwrap_err().contains("no wall"));
        assert!(cli_out(&["commands"]).unwrap().contains("\"wall\""));
    }

    #[test]
    fn version_names_the_release() {
        let line = format!("bimcraft-cli {}\n", env!("CARGO_PKG_VERSION"));
        assert_eq!(cli_out(&["--version"]).unwrap(), line);
        assert_eq!(cli_out(&["-V"]).unwrap(), line);
        assert!(cli_out(&["--version", "x"]).unwrap_err().contains("USAGE"));
    }

    /// A synthetic Revit project on disk, as a test file name in a folder of its own.
    #[cfg(feature = "rvt")]
    fn revit_file(name: &str, bytes: &[u8]) -> String {
        let dir = std::env::temp_dir().join(format!("bimcraft-cli-rvt-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[cfg(feature = "rvt")]
    #[test]
    fn info_of_a_revit_file_shows_the_release_the_last_save_the_levels_and_the_counts() {
        use bimcraft_rvt::project_fixture::{Lev, Project, Rec};
        let mut p = Project::new(2024);
        p.saved_by = "jdoe".into();
        p.recs = vec![Rec::new(100, -2_000_011), Rec::new(101, -2_000_011), Rec::new(200, -2_000_023), Rec::new(300, -2_009_999)];
        p.levels = vec![
            Lev::new(11, "Level 2", 9.84251968503937),
            Lev { story: Some(true), ..Lev::new(10, "Level 1", 0.0) },
            Lev { story: Some(false), owner: Some(4321), ..Lev::new(12, "Inside a family", 4.0) },
        ];
        // Its own name: another test writes a house.rvt of its own in the same folder, at the same time.
        let path = revit_file("info.rvt", &p.file());
        let info: Value = serde_json::from_str(&cli_out(&["info", &path]).unwrap()).unwrap();
        assert_eq!(info["revit"]["release"], 2024);
        assert_eq!(info["revit"]["worksharing"], "Not enabled");
        assert_eq!(info["saved_by"], "jdoe");
        assert!(info["saved_to"].as_str().unwrap().ends_with("house.rvt"), "the path the file says it was saved to");
        assert_eq!(info["elements"]["levels"][0]["name"], "Level 1");
        assert_eq!(info["elements"]["levels"][1]["elevation"], 3000.0, "millimetres");
        assert_eq!(info["elements"]["levels"][0]["building_story"], true);
        assert!(info["elements"]["levels"][1]["building_story"].is_null(), "a block with no setting says none");
        assert_eq!(info["elements"]["levels"].as_array().unwrap().len(), 2, "a level inside another element is not one");
        assert_eq!(info["elements"]["owned_levels"], json!([12]));
        let cat = |id: i64| info["elements"]["categories"].as_array().unwrap().iter().find(|c| c["category"] == id).cloned();
        assert_eq!(cat(-2_000_011).unwrap()["name"], "Walls");
        assert_eq!(cat(-2_000_011).unwrap()["elements"], 2);
        assert_eq!(cat(-2_000_240).unwrap()["elements"], 3, "the levels are elements too");
        assert!(cat(-2_009_999).unwrap()["name"].is_null(), "a category with no known name has none");
        assert_eq!(info["elements"]["total"], 7);
        // The saver's name and the path stay out of everything but the report: the project of the same file has neither.
        let mut opened = Vec::new();
        cli(&["run".into(), path.clone(), "--save".into(), format!("{path}.bimc")], &mut opened).unwrap();
        // Zipped, as a project is saved: its JSON read out of the zip.
        let project = bimcraft_core::bimc::unpack(std::fs::read(format!("{path}.bimc")).unwrap(), u64::MAX).unwrap();
        assert!(!project.contains("jdoe") && !project.contains(&path), "the saver's name or the path got into the project");
        let detail: Value = serde_json::from_str(&cli_out(&["info", &path, "--elements-detail"]).unwrap()).unwrap();
        assert_eq!(detail["elements"]["elements_detail_placed_count"], 4);
        assert_eq!(detail["elements"]["partitions_count"], 1);
        let wall_det = detail["elements"]["elements_detail"].as_array().unwrap().iter().find(|e| e["id"] == 100).unwrap();
        assert_eq!(wall_det["category_name"], "Walls");
        assert!(wall_det["bbox_min_mm"].is_array() && wall_det["bbox_max_mm"].is_array() && wall_det["location_mm"].is_array());
    }

    #[cfg(feature = "rvt")]
    #[test]
    fn run_and_convert_open_a_revit_file_and_save_it_as_a_project_or_ifc() {
        let path = revit::tests::house("house.rvt");
        let (project, ifc, converted) = (format!("{path}.bimc"), format!("{path}.ifc"), format!("{path}-converted.ifc"));
        let out = cli_out(&["run", &path, "--cmd", r#"elements {"category": "wall"}"#, "--save", &project, "--save", &ifc]).unwrap();
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!((lines[0]["format"].as_str(), lines[0]["name"].as_str()), (Some("Revit 2024"), Some("house")), "{out}");
        assert_eq!(lines[0]["elements"], json!({"level": 2, "wall": 1}));
        assert_eq!(lines[0]["skipped"], json!([]));
        assert_eq!(lines[1]["elements"][0]["end"], json!([6096.0, 0.0]), "20 ft in millimetres");
        assert!(std::fs::read_to_string(&ifc).unwrap().contains("IFCWALL("));
        // What was saved opens again as a project of its own.
        let info: Value = serde_json::from_str(&cli_out(&["info", &project]).unwrap()).unwrap();
        assert_eq!(info["counts"], json!({"level": 2, "wall": 1}));
        cli_out(&["convert", &path, &converted]).unwrap();
        assert!(std::fs::read_to_string(&converted).unwrap().contains("IFCWALL("));
        for f in [project, ifc, converted] {
            let _ = std::fs::remove_file(f);
        }
    }

    #[cfg(feature = "rvt")]
    #[test]
    fn revit_import_package_uses_one_revision_and_resolves_links_from_the_output() {
        use bimcraft_core::revit_source::RevitSource;

        let host = revit::tests::house("package-host.rvt");
        let source = cli_out(&["source", &host]).unwrap();
        let source: Value = serde_json::from_str(&source).unwrap();
        let sha = source["document"]["sha256"].as_str().unwrap();
        let root = std::path::Path::new(&host).with_extension("package");
        let references = root.join("references");
        let projects = root.join("projects");
        std::fs::create_dir_all(&references).unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        let target = projects.join("companion.bimc");
        let output = projects.join("assembled.bimc");
        let manifest = references.join("import.json");
        let link_file = references.join("links.json");
        let target_hash = "ab".repeat(32);
        let mut companion = Session::new();
        let mut target_source = RevitSource::default();
        target_source.document.sha256 = Some(target_hash.clone());
        companion.model_mut().revit_source = Some(target_source.into());
        companion.execute("save", &json!({"path":target})).unwrap();
        std::fs::write(&manifest, json!({"links":"links.json","details":"details.json"}).to_string()).unwrap();
        std::fs::write(references.join("details.json"), json!({"sourceSha256":sha,"lines":{},"views":{}}).to_string()).unwrap();
        let mut links = json!({
            "sourceSha256":sha,
            "types":[{"id":11,"name":"Companion.rvt","nested":false}],
            "instances":[{"id":12,"type":11,"uid":"ec3d1dae-0e41-44fa-b9df-32fd7e8a6c73-0000000c",
                "transform":{"origin":[111,222,333],"x":[1,0,0],"y":[0,1,0],"z":[0,0,1]}}],
            "targetModels":{"11":{"path":"companion.bimc","sourceSha256":target_hash}}
        });
        std::fs::write(&link_file, links.to_string()).unwrap();
        let (manifest, output_arg) = (manifest.to_string_lossy(), output.to_string_lossy());
        let args = ["import-revit", &host, &manifest, &output_arg];
        let result: Value = serde_json::from_str(&cli_out(&args).unwrap()).unwrap();
        assert_eq!(result["references"]["details"]["detail_lines_added"], 0);
        assert_eq!(result["references"]["links"]["revit_links"][0]["source_id"], 12);
        assert_eq!(result["references"]["links"]["revit_links"][0]["raised"], 333.0);
        let reopened = cli_out(&["run", &output_arg, "--cmd", r#"links {"kind":"projects"}"#]).unwrap();
        let reported: Value = serde_json::from_str(reopened.lines().last().unwrap()).unwrap();
        assert_eq!(reported["projects"][0]["status"], "loaded");
        assert_eq!(reported["projects"][0]["path_type"], "relative");
        let companion_before = std::fs::read(&target).unwrap();
        let error = cli_out(&["import-revit", &host, &manifest, &target.to_string_lossy()]).unwrap_err();
        assert!(error.contains("output is also a linked project"), "{error}");
        assert_eq!(std::fs::read(&target).unwrap(), companion_before);
        let saved = std::fs::read(&output).unwrap();
        links["sourceSha256"] = json!("0".repeat(64));
        std::fs::write(&link_file, links.to_string()).unwrap();
        let error = cli_out(&args).unwrap_err();
        assert!(error.contains("links.json") && error.contains("different host revision"), "{error}");
        assert_eq!(std::fs::read(&output).unwrap(), saved);
        links["sourceSha256"] = json!(sha);
        links["targetModels"]["11"]["sourceSha256"] = json!("0".repeat(64));
        std::fs::write(&link_file, links.to_string()).unwrap();
        let error = cli_out(&args).unwrap_err();
        assert!(error.contains("does not match the bound Revit revision"), "{error}");
        assert_eq!(std::fs::read(&output).unwrap(), saved);
        std::fs::remove_dir_all(&root).unwrap();
        let _ = std::fs::remove_file(host);
    }

    #[test]
    fn revit_source_family_formulas_evaluate_without_changing_the_project() {
        use bimcraft_core::revit_source::RevitSource;

        let length = "autodesk.spec.aec:length-2.0.0";
        let mut session = Session::new();
        let source = RevitSource {
            project_semantics: Some(json!({"families":[{"name":"Symbol","types":[{"id":18,"name":"Standard"}],"formulas":[
                {"name":"Offset","formula":"if(Input < -100 mm, 0 mm, if(Input > 100 mm, 200 mm, Input + 100 mm))","spec":length,"instance":true},
                {"name":"Twice","formula":"Offset * 2","spec":length,"instance":true},
                {"name":"Missing","formula":"Unprovided + 2 mm","spec":length,"instance":true},
                {"name":"Loop","formula":"Loop + 1 mm","spec":length,"instance":true}
            ]}]})),
            ..RevitSource::default()
        };
        session.model_mut().revit_source = Some(source.into());
        let file = std::env::temp_dir().join(format!("bimcraft-cli-revit-formulas-{}.bimc", std::process::id()));
        session.execute("save", &json!({"path":file})).unwrap();
        let before = std::fs::read(&file).unwrap();
        let run = |values| {
            let result = cli_out(&["source", &file.to_string_lossy(), "--formulas", "18", values]).unwrap();
            serde_json::from_str::<Value>(&result).unwrap()
        };
        let data = run(r#"{"Input":10}"#);
        assert_eq!(data["formulas"]["Offset"]["value"], 110.0);
        assert_eq!(data["formulas"]["Offset"]["unit"], "mm");
        assert_eq!(data["formulas"]["Twice"]["value"], 220.0);
        assert!(data["formulas"]["Missing"]["error"].as_str().unwrap().contains("Unprovided"));
        assert!(data["formulas"]["Loop"]["error"].as_str().unwrap().contains("cycle"));
        assert_eq!(run(r#"{"Input":-150}"#)["formulas"]["Offset"]["value"], 0.0);
        assert_eq!(run(r#"{"Input":150}"#)["formulas"]["Offset"]["value"], 200.0);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        let _ = std::fs::remove_file(file);
    }

    #[cfg(feature = "rvt")]
    #[test]
    fn a_revit_file_that_does_not_open_is_an_error_that_names_it_and_saves_nothing() {
        let fake = revit_file("fake.rvt", b"this is not a Revit file at all");
        let out = format!("{fake}.ifc");
        for args in [vec!["run", "--sample", &fake], vec!["convert", &fake, &out]] {
            let e = cli_out(&args).unwrap_err();
            assert!(e.contains("fake.rvt") && e.contains("Compound File"), "{e}");
        }
        assert!(!std::path::Path::new(&out).exists());
    }

    #[cfg(feature = "rvt")]
    #[test]
    fn info_of_a_file_that_is_not_a_project_or_not_revit_says_what_is_wrong() {
        let not = revit_file("fake.rvt", b"this is not a Revit file at all");
        let e = cli_out(&["info", &not]).unwrap_err();
        assert!(e.contains("fake.rvt") && e.contains("Compound File"), "{e}");
        // A file with the metadata and no partition (a family, say) still shows what it has, and says why it has no elements.
        let bytes = bimcraft_rvt::fixture::container(&[(
            "BasicFileInfo",
            &bimcraft_rvt::fixture::basic_file_info(&bimcraft_rvt::fixture::Basic::default()),
        )]);
        let family = revit_file("chair.rfa", &bytes);
        let info: Value = serde_json::from_str(&cli_out(&["info", &family]).unwrap()).unwrap();
        assert_eq!(info["revit"]["release"], 2024);
        assert!(info["elements"]["error"].as_str().unwrap().contains("Formats/Latest"), "{info}");
        assert!(cli_out(&["info", "/no/such/file.rvt"]).unwrap_err().contains("/no/such/file.rvt"));
    }

    #[cfg(not(feature = "rvt"))]
    #[test]
    fn a_build_without_revit_support_says_so_and_how_to_get_it() {
        for args in [vec!["info", "x.rvt"], vec!["run", "x.rvt"], vec!["convert", "x.rvt", "y.ifc"]] {
            let e = cli_out(&args).unwrap_err();
            assert!(e.contains("without Revit support") && e.contains("`rvt` feature"), "{e}");
        }
    }
}
