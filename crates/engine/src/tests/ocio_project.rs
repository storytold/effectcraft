//! Project Settings ▸ Color ▸ OCIO Config: choosing a config, the studio default for new
//! projects, the `OCIO` environment variable's override, the working space from the config's
//! scene_linear role, and configs that can't be read.
//!
//! The configs are synthetic, written here: their matrices are derived from the working spaces'
//! published primaries (`ColorSpace::to_xyz`), and their names are deliberately unlike any real
//! config's, so a match can only be numerical.

use std::path::{Path, PathBuf};

use effectcraft_color::ColorSpace;
use effectcraft_color::space::{invert, mul};
use effectcraft_effects::ocio_config::Config;
use effectcraft_project::ColorEngine;
use serde_json::{Value, json};

use crate::{Event, Session, ocio_project};

fn tmp(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!("ec-ocio-project-{}-{}-{name}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The linear-light matrix from working space `ws` to ACES2065-1, as an OCIO 4×4 row list.
fn to_ap0(ws: ColorSpace) -> String {
    let m = mul(&invert(&ColorSpace::Aces2065.to_xyz()), &ws.to_xyz());
    let r = |i: usize| format!("{}, {}, {}, 0", m[i][0], m[i][1], m[i][2]);
    format!("[{}, {}, {}, 0, 0, 0, 1]", r(0), r(1), r(2))
}

/// A config whose scene_linear space is linear light in `ws`'s primaries, its reference
/// ACES2065-1; `interchange` adds the aces_interchange role.
fn config_text(ws: ColorSpace, interchange: bool) -> String {
    let role = if interchange { "  aces_interchange: Studio Archive\n" } else { "" };
    format!(
        "ocio_profile_version: 2\nname: synthetic test config\nroles:\n  scene_linear: Studio Working\n{role}  default: Studio Archive\n\
         colorspaces:\n  - !<ColorSpace>\n    name: Studio Archive\n  - !<ColorSpace>\n    name: Studio Working\n    \
         to_scene_reference: !<MatrixTransform> {{matrix: {}}}\n\
         displays:\n  Monitor A:\n    - !<View> {{name: Plain, colorspace: Studio Working}}\n\
         looks:\n  - !<Look>\n    name: Warm\n    process_space: Studio Working\n    transform: !<CDLTransform> {{slope: [1.1, 1, 0.9]}}\n",
        to_ap0(ws)
    )
}

fn write_config(dir: &Path, name: &str, ws: ColorSpace) -> String {
    let p = dir.join(name);
    std::fs::write(&p, config_text(ws, true)).unwrap();
    p.to_string_lossy().into_owned()
}

fn session() -> Session {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 32, "height": 18, "duration": 1})).unwrap();
    s
}

fn toasts(s: &mut Session) -> Vec<String> {
    s.drain_events()
        .into_iter()
        .filter_map(|e| match e {
            Event::Toast { message, .. } => Some(message),
            _ => None,
        })
        .collect()
}

/// An `aces_interchange` role that names a data space, or a scene-linear space that clamps
/// negative values, isn't taken for ACES2065-1: data passes through, and a clamp is no matrix.
#[test]
fn a_data_interchange_or_a_clamping_space_is_not_aces2065() {
    let parse = |t: &str| Config::parse(t, Path::new(".")).unwrap();
    let data = "ocio_profile_version: 2\nroles:\n  scene_linear: Studio Working\n  aces_interchange: Raw\n  default: Studio Archive\n\
                colorspaces:\n  - !<ColorSpace>\n    name: Studio Archive\n  - !<ColorSpace>\n    name: Studio Working\n    \
                to_scene_reference: !<MatrixTransform> {matrix: [2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1]}\n  \
                - !<ColorSpace>\n    name: Raw\n    isdata: true\n";
    assert!(ocio_project::resolve_working_space(&parse(data)).is_err(), "a data space names no primaries");
    let clamp = "ocio_profile_version: 2\nroles:\n  scene_linear: Studio Working\n  aces_interchange: Studio Archive\n  default: Studio Archive\n\
                 colorspaces:\n  - !<ColorSpace>\n    name: Studio Archive\n  - !<ColorSpace>\n    name: Studio Working\n    \
                 to_scene_reference: !<RangeTransform> {min_in_value: 0, min_out_value: 0}\n";
    assert!(ocio_project::resolve_working_space(&parse(clamp)).is_err(), "a clamp below zero is not ACES2065-1");
    // Below every probe colour: no probe sees it, the conversion's steps do.
    let deep = clamp.replace("min_in_value: 0, min_out_value: 0", "min_in_value: -1, min_out_value: -1");
    assert!(ocio_project::resolve_working_space(&parse(&deep)).is_err(), "a clamp at -1 is not ACES2065-1 either");
}

#[test]
fn scene_linear_is_identified_by_its_numbers_not_its_name() {
    let parse = |t: &str| Config::parse(t, Path::new(".")).unwrap();
    for ws in [ColorSpace::AcesCg, ColorSpace::Aces2065] {
        let (_, got) = ocio_project::resolve_working_space(&parse(&config_text(ws, true))).unwrap();
        assert_eq!(got, ws);
    }
    // The published ACES studio and CG configs name ACEScg's matrix by its built-in style.
    let published = "ocio_profile_version: 2.4\nroles:\n  aces_interchange: ACES2065-1\n  scene_linear: ACEScg\n\
                     colorspaces:\n  - !<ColorSpace>\n    name: ACES2065-1\n  - !<ColorSpace>\n    name: ACEScg\n    \
                     to_scene_reference: !<BuiltinTransform> {style: ACEScg_to_ACES2065-1}\n";
    let (name, got) = ocio_project::resolve_working_space(&parse(published)).unwrap();
    assert_eq!((name.as_str(), got), ("ACEScg", ColorSpace::AcesCg));
    // Linear Rec. 709 (a Blender-style config): identified, and refused by name of its primaries.
    let e = ocio_project::resolve_working_space(&parse(&config_text(ColorSpace::Rec709, true))).unwrap_err();
    assert!(e.contains(ColorSpace::Rec709.label()) && e.contains(ColorSpace::AcesCg.label()), "{e}");
    // Without the aces_interchange role nothing anchors the numbers: refused, not guessed.
    let e = ocio_project::resolve_working_space(&parse(&config_text(ColorSpace::AcesCg, false))).unwrap_err();
    assert!(e.contains("aces_interchange"), "{e}");
}

/// Choosing another config sets its working space, unless the same command asks for one it
/// can't use: that is refused, as it is with the config unchanged, and nothing is changed.
#[test]
fn a_config_switch_refuses_a_working_space_it_cannot_use() {
    let d = tmp("switch-ws");
    let (a, b) = (write_config(&d, "a.ocio", ColorSpace::AcesCg), write_config(&d, "b.ocio", ColorSpace::AcesCg));
    let missing = d.join("gone.ocio").to_string_lossy().into_owned();
    let mut s = session();
    s.execute("file.projectSettings", json!({"ocioConfig": a})).unwrap();
    let before = s.project.settings.clone();
    for (cfg, why) in [(&b, "a readable config"), (&missing, "an unreadable config"), (&String::new(), "the built-in config")] {
        let r = s.execute("file.projectSettings", json!({"ocioConfig": cfg, "workingSpace": "srgb"}));
        assert!(r.is_err(), "{why}: {r:?}");
        assert_eq!(s.project.settings, before, "{why}");
    }
    // Resent unchanged (the form), the config's working space is still chosen for it.
    s.execute("file.projectSettings", json!({"ocioConfig": b, "workingSpace": "acescg"})).unwrap();
    assert_eq!(s.project.settings.ocio_config.as_deref(), Some(b.as_str()));
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn chosen_config_sets_the_working_space_and_survives_save_and_open() {
    let d = tmp("persist");
    let cfg = write_config(&d, "studio.ocio", ColorSpace::AcesCg);
    let mut s = session();
    s.execute("file.projectSettings", json!({"workingSpace": "rec709"})).unwrap();
    let r = s.execute("file.projectSettings", json!({"ocioConfig": cfg})).unwrap();
    let st = &s.project.settings;
    assert_eq!((st.color_engine, st.working_space, st.ocio_config.as_deref()), (ColorEngine::Ocio, Some(ColorSpace::AcesCg), Some(cfg.as_str())));
    assert_eq!(r["ocio"]["source"], "project");
    assert_eq!(r["ocio"]["looks"]["applied"], false, "listed, never presented as applied");
    assert!(r["ocio"]["looks"]["items"].as_array().is_some_and(|l| !l.is_empty()));
    // The form sends every field again: an unchanged config with another working space is refused.
    assert!(s.execute("file.projectSettings", json!({"ocioConfig": cfg, "workingSpace": "aces2065"})).is_err());
    let path = d.join("p.ecproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let mut o = Session::default();
    o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(o.project.settings, s.project.settings);
    // Clearing goes back to the built-in config.
    o.execute("file.projectSettings", json!({"ocioConfig": null})).unwrap();
    assert!(o.project.settings.ocio_config.is_none());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn projects_without_a_config_save_and_load_as_before() {
    let d = tmp("old");
    let mut s = session();
    let path = d.join("p.ecproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("ocio"), "no new key in files without a config");
    let mut o = Session::default();
    o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert!(o.project.settings.ocio_config.is_none());
    o.execute("file.save", json!({})).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "saved again byte for byte");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn studio_default_seeds_new_projects_only() {
    let d = tmp("studio");
    let cfg = write_config(&d, "studio.ocio", ColorSpace::Aces2065);
    let mut s = session();
    let before = s.project.settings.clone();
    s.execute("prefs.set", json!({"key": "project.defaultOcioConfig", "value": cfg})).unwrap();
    assert_eq!(s.project.settings, before, "the open project keeps its settings");
    let r = s.execute("file.newProject", json!({})).unwrap();
    let st = &s.project.settings;
    assert_eq!((st.color_engine, st.working_space, st.ocio_config.as_deref()), (ColorEngine::Ocio, Some(ColorSpace::Aces2065), Some(cfg.as_str())));
    assert_eq!(r["ocio"]["source"], "studioDefault");
    assert!(!s.is_dirty(), "a new project is not modified by its defaults");
    // A studio default whose scene_linear isn't a working space leaves new projects as they were.
    let bad = write_config(&d, "linear709.ocio", ColorSpace::Rec709);
    s.execute("prefs.set", json!({"key": "project.defaultOcioConfig", "value": bad})).unwrap();
    toasts(&mut s);
    s.execute("file.newProject", json!({})).unwrap();
    assert_eq!(s.project.settings, effectcraft_project::ProjectSettings::default());
    assert!(!toasts(&mut s).is_empty(), "says why");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn ocio_environment_variable_overrides_without_rewriting_the_project() {
    let d = tmp("env");
    let project_cfg = write_config(&d, "project.ocio", ColorSpace::AcesCg);
    let env_cfg = write_config(&d, "env.ocio", ColorSpace::Aces2065);
    let mut s = session();
    s.execute("file.projectSettings", json!({"ocioConfig": project_cfg})).unwrap();
    let path = d.join("p.ecproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let saved = s.project.settings.clone();

    let mut o = Session { ocio_env: Some(env_cfg.clone()), ..Default::default() };
    let r = o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(o.project.settings, saved, "opening never rewrites the project's colour settings");
    assert_eq!((r["ocio"]["source"].as_str(), r["ocio"]["path"].as_str()), (Some("env"), Some(env_cfg.as_str())));
    assert_eq!(r["ocio"]["workingSpace"], "aces2065");
    assert!(r["ocioNotice"].is_string(), "the mismatch with the saved working space is reported");
    // While the variable is set, the project's own choice is locked, as Nuke documents.
    assert!(o.execute("file.projectSettings", json!({"ocioConfig": null})).is_err());
    // A form that sends the same values again still applies its other fields.
    o.execute("file.projectSettings", json!({"ocioConfig": project_cfg, "bitDepth": 32})).unwrap();
    assert_eq!(o.project.settings.ocio_config, saved.ocio_config);
    // New projects use the variable's config too.
    o.execute("file.newProject", json!({})).unwrap();
    assert_eq!((o.project.settings.color_engine, o.project.settings.working_space), (ColorEngine::Ocio, Some(ColorSpace::Aces2065)));
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn unsupported_scene_linear_is_refused_and_changes_nothing() {
    let d = tmp("refuse");
    let cfg = write_config(&d, "linear709.ocio", ColorSpace::Rec709);
    let mut s = session();
    let before = s.project.settings.clone();
    let e = s.execute("file.projectSettings", json!({"ocioConfig": cfg})).unwrap_err().to_string();
    assert!(e.contains(ColorSpace::AcesCg.label()), "names what is supported: {e}");
    assert_eq!(s.project.settings, before);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_missing_config_falls_back_without_failing() {
    let d = tmp("missing");
    let cfg = write_config(&d, "gone.ocio", ColorSpace::AcesCg);
    let mut s = session();
    s.execute("file.projectSettings", json!({"ocioConfig": cfg})).unwrap();
    let path = d.join("p.ecproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    std::fs::remove_file(&cfg).unwrap();

    let mut o = Session::default();
    let r = o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(o.project.settings, s.project.settings, "the path is kept for when the file is back");
    assert_eq!((&r["ocio"]["loaded"], &r["ocio"]["fallback"]), (&json!(false), &json!("builtIn")));
    assert!(!toasts(&mut o).is_empty(), "the fallback is reported");
    // Other settings still change.
    o.execute("file.projectSettings", json!({"ocioConfig": cfg, "bitDepth": 16})).unwrap();
    assert_eq!(o.project.settings.bit_depth, effectcraft_project::BitDepth::Bpc16);
    // Choosing a missing file is kept too, on the built-in config, and says so.
    let other = d.join("not-there.ocio").to_string_lossy().into_owned();
    let r = o.execute("file.projectSettings", json!({"ocioConfig": other})).unwrap();
    assert!(r["notes"].as_array().is_some_and(|n| !n.is_empty()), "{r}");
    assert_eq!(r["ocio"]["loaded"], Value::Bool(false));
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn an_unusable_environment_config_is_said_once_per_session_and_reported_every_time() {
    let d = tmp("env-once");
    let env_cfg = write_config(&d, "linear709.ocio", ColorSpace::Rec709);
    let mut s = Session { ocio_env: Some(env_cfg), ..Default::default() };
    let mut said = 0;
    for _ in 0..3 {
        let r = s.execute("file.newProject", json!({})).unwrap();
        assert!(r["ocioNotice"].is_string(), "each result reports it: {r}");
        said += toasts(&mut s).len();
    }
    assert_eq!(said, 1, "one notice for the session");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn relative_paths_are_the_project_folders_and_survive_save_as_elsewhere() {
    let d = tmp("relative");
    std::fs::create_dir_all(d.join("configs")).unwrap();
    let cfg = write_config(&d.join("configs"), "studio.ocio", ColorSpace::AcesCg);
    let mut s = session();
    // Unsaved: nothing to take it from, so refused and nothing changes.
    let before = s.project.settings.clone();
    let e = s.execute("file.projectSettings", json!({"ocioConfig": "configs/studio.ocio"})).unwrap_err().to_string();
    assert!(e.contains("save"), "{e}");
    assert_eq!(s.project.settings, before);
    let first = d.join("p.ecproj");
    s.execute("file.saveAs", json!({"path": first.to_string_lossy()})).unwrap();
    let r = s.execute("file.projectSettings", json!({"ocioConfig": "configs/studio.ocio"})).unwrap();
    assert_eq!(r["ocio"]["loaded"], true, "{r}");
    let stored = s.project.settings.ocio_config.clone().unwrap();
    assert!(Path::new(&stored).is_absolute() && std::fs::canonicalize(&stored).unwrap() == std::fs::canonicalize(&cfg).unwrap());
    // Save As in another folder still names the same file.
    std::fs::create_dir_all(d.join("elsewhere")).unwrap();
    let second = d.join("elsewhere/p.ecproj");
    s.execute("file.saveAs", json!({"path": second.to_string_lossy()})).unwrap();
    let mut o = Session::default();
    let r = o.execute("file.open", json!({"path": second.to_string_lossy()})).unwrap();
    assert_eq!((o.project.settings.ocio_config.as_deref(), &r["ocio"]["loaded"]), (Some(stored.as_str()), &json!(true)));
    // A file written with a relative path opens with it taken from its own folder.
    s.execute("file.saveAs", json!({"path": first.to_string_lossy()})).unwrap();
    let text = std::fs::read_to_string(&first).unwrap().replace(&serde_json::to_string(&stored).unwrap(), "\"configs/studio.ocio\"");
    assert!(text.contains("\"configs/studio.ocio\""));
    std::fs::write(&first, text).unwrap();
    let r = o.execute("file.open", json!({"path": first.to_string_lossy()})).unwrap();
    assert_eq!(r["ocio"]["loaded"], true, "{r}");
    let _ = std::fs::remove_dir_all(d);
}

/// A project (or template) reached through a link: a relative config is beside the file the link
/// leads to, as its footage is, also when another config of that name is beside the link.
#[cfg(unix)]
#[test]
fn a_linked_projects_relative_config_is_beside_the_file_it_leads_to() {
    let d = std::fs::canonicalize(tmp("linked")).unwrap();
    let (real, links) = (d.join("real"), d.join("links"));
    for dir in [&real, &links] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let cfg = write_config(&real, "studio.ocio", ColorSpace::AcesCg);
    write_config(&links, "studio.ocio", ColorSpace::Aces2065);
    let (file, link) = (real.join("p.ecproj"), links.join("p.ecproj"));
    let mut s = session();
    s.execute("file.saveAs", json!({"path": file.to_string_lossy()})).unwrap();
    std::os::unix::fs::symlink(&file, &link).unwrap();

    // Chosen in Project Settings.
    let mut s = session();
    s.execute("file.open", json!({"path": link.to_string_lossy()})).unwrap();
    s.execute("file.projectSettings", json!({"ocioConfig": "studio.ocio"})).unwrap();
    assert_eq!(s.project.settings.ocio_config.as_deref(), Some(cfg.as_str()), "chosen");
    s.execute("file.save", json!({})).unwrap();

    // Read from the file.
    let text = std::fs::read_to_string(&file).unwrap().replace(&serde_json::to_string(&cfg).unwrap(), "\"studio.ocio\"");
    assert!(text.contains("\"studio.ocio\""));
    std::fs::write(&file, text).unwrap();
    let mut o = session();
    let r = o.execute("file.open", json!({"path": link.to_string_lossy()})).unwrap();
    assert_eq!((o.project.settings.ocio_config.as_deref(), &r["ocio"]["loaded"]), (Some(cfg.as_str()), &json!(true)), "opened: {r}");

    // Read from a template.
    let mut n = session();
    n.execute("prefs.set", json!({"values": {"project.useTemplate": true, "project.templatePath": link.to_string_lossy()}})).unwrap();
    n.execute("file.newProject", json!({})).unwrap();
    assert_eq!(n.project.settings.ocio_config.as_deref(), Some(cfg.as_str()), "template");
    let _ = std::fs::remove_dir_all(d);
}

/// A config on another computer's share, stored in a local project, which opening it refuses to
/// follow: the share path (that loads when it is chosen), a local config, and the project.
#[cfg(unix)]
fn refused_share(name: &str) -> (PathBuf, String, String, String) {
    let d = std::fs::canonicalize(tmp(name)).unwrap();
    let local = write_config(&d, "local.ocio", ColorSpace::AcesCg);
    // `//tmp/…` is a share path to the stored-path rules and the same file to Unix.
    let share = format!("/{}", write_config(&d, "share.ocio", ColorSpace::Aces2065));
    let file = d.join("p.ecproj").to_string_lossy().into_owned();
    let mut s = session();
    s.execute("file.projectSettings", json!({"ocioConfig": share})).unwrap();
    s.execute("file.saveAs", json!({"path": file})).unwrap();
    (d, share, local, file)
}

/// Refusing the path a project stores says nothing about the same path as the default config, as
/// the `OCIO` variable's, or chosen by the user.
#[cfg(unix)]
#[test]
fn a_refused_stored_path_is_refused_only_as_the_projects_own() {
    let (d, share, local, file) = refused_share("refused-only");
    let open = |mut s: Session| {
        let r = s.execute("file.open", json!({"path": file})).unwrap();
        (s, r["ocio"]["loaded"].clone())
    };
    let (mut s, loaded) = open(Session::default());
    assert_eq!(loaded, false, "the project's own");
    // Chosen again after another one. A failed command leaves it refused.
    s.execute("file.projectSettings", json!({"ocioConfig": local})).unwrap();
    s.execute("file.projectSettings", json!({"ocioConfig": share, "hdr": "nonsense"})).unwrap_err();
    assert!(s.ocio_refused.is_some());
    let r = s.execute("file.projectSettings", json!({"ocioConfig": share})).unwrap();
    assert_eq!(r["ocio"]["loaded"], true, "chosen: {r}");
    // The default for new projects.
    let (mut s, _) = open(Session::default());
    s.execute("prefs.set", json!({"key": "project.defaultOcioConfig", "value": share})).unwrap();
    let r = s.execute("file.newProject", json!({})).unwrap();
    assert_eq!((&r["ocioNotice"], s.project.settings.working_space), (&Value::Null, Some(ColorSpace::Aces2065)), "default: {r}");
    // The environment variable's.
    let (_, loaded) = open(Session { ocio_env: Some(share), ..Default::default() });
    assert_eq!(loaded, true, "variable");
    let _ = std::fs::remove_dir_all(d);
}

/// File ▸ New from a saved template follows its OCIO config path as opening a project does.
#[cfg(unix)]
#[test]
fn a_project_created_from_a_template_follows_its_config_path_as_open_does() {
    let (d, share, local, _) = refused_share("template-create");
    let config: std::sync::Arc<dyn crate::config::ConfigStore> = std::sync::Arc::new(crate::config::MemoryConfig::default());
    let new = || Session { config: Some(config.clone()), ..Default::default() };
    let mut s = new();
    s.execute("comp.new", json!({"width": 32, "height": 18, "duration": 1})).unwrap();
    for (name, path) in [("share", share.as_str()), ("relative", "local.ocio")] {
        s.execute("file.projectSettings", json!({"ocioConfig": local})).unwrap();
        std::sync::Arc::make_mut(&mut s.project).settings.ocio_config = Some(path.into());
        s.execute("templates.saveAs", json!({"name": name})).unwrap();
    }
    let mut n = new();
    n.execute("templates.create", json!({"id": "user/share.ectemplate"})).unwrap();
    assert_eq!(n.ocio_status()["loaded"], false, "another computer's share is refused");
    assert!(toasts(&mut n).iter().any(|t| t.contains("OCIO config")), "and said");
    // Taken from the folder the project is created in.
    let mut n = new();
    n.execute("templates.create", json!({"id": "user/relative.ectemplate", "projectPath": d.join("new.ecproj").to_string_lossy()})).unwrap();
    assert_eq!((n.project.settings.ocio_config.as_deref(), &n.ocio_status()["loaded"]), (Some(local.as_str()), &json!(true)));
    let _ = std::fs::remove_dir_all(d);
}

/// Services that can't see one file (an agent's confinement, a missing share).
struct Hiding(String);
impl crate::Services for Hiding {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn stamp(&self, path: &str) -> Option<(u64, u128)> {
        if path == self.0 { None } else { crate::FsServices.stamp(path) }
    }
}

#[test]
fn a_config_the_session_may_not_read_is_not_loaded() {
    let d = tmp("hidden");
    let cfg = write_config(&d, "studio.ocio", ColorSpace::AcesCg);
    let mut s = session();
    s.execute("file.projectSettings", json!({"ocioConfig": cfg})).unwrap();
    let path = d.join("p.ecproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let mut o = Session { services: std::sync::Arc::new(Hiding(cfg)), ..Default::default() };
    let r = o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!((&r["ocio"]["loaded"], &r["ocio"]["fallback"]), (&json!(false), &json!("builtIn")), "{r}");
    assert!(r["ocio"]["looks"].is_null(), "nothing of the file is shown");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_refused_stored_path_sent_back_unchanged_does_not_block_other_settings() {
    let d = tmp("refused-kept");
    let cfg = write_config(&d, "studio.ocio", ColorSpace::AcesCg);
    let mut s = session();
    s.execute("file.projectSettings", json!({"ocioConfig": cfg})).unwrap();
    let path = d.join("p.ecproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    // Also with spaces or a line break around it: the form sends the stored value exactly.
    for url in ["https://example.com/studio.ocio", " https://example.com/studio.ocio ", "https://example.com/studio.ocio\n"] {
        std::fs::write(&path, saved.replace(&serde_json::to_string(&cfg).unwrap(), &serde_json::to_string(url).unwrap())).unwrap();
        let mut o = Session::default();
        let r = o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
        assert_eq!((o.project.settings.ocio_config.as_deref(), &r["ocio"]["loaded"]), (Some(url), &json!(false)));
        // The reason it was refused, not a relative path's (the project was opened from a file).
        let error = r["ocio"]["error"].as_str().unwrap_or_default();
        assert!(!error.is_empty() && !error.contains("no folder"), "{url:?}: {error}");
        o.execute("file.projectSettings", json!({"ocioConfig": url, "bitDepth": 16})).unwrap();
        assert_eq!(o.project.settings.bit_depth, effectcraft_project::BitDepth::Bpc16, "{url:?}");
        assert!(o.execute("file.projectSettings", json!({"ocioConfig": "/a.ocio\n/b.ocio"})).is_err(), "a changed value is still checked");
    }
    let _ = std::fs::remove_dir_all(d);
}

/// Services confined to one folder, like an agent's automation roots.
struct Rooted(PathBuf);
impl crate::Services for Rooted {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if !self.may_read(path) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "outside"));
        }
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn stamp(&self, path: &str) -> Option<(u64, u128)> {
        if self.may_read(path) { crate::FsServices.stamp(path) } else { None }
    }
    fn read_restricted(&self) -> bool {
        true
    }
    fn may_read(&self, path: &str) -> bool {
        Path::new(path).starts_with(&self.0)
    }
}

#[test]
fn a_confined_session_does_not_load_a_config_whose_luts_are_outside_its_folders() {
    let d = tmp("confined");
    let (root, outside) = (d.join("root"), d.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let lut = |dir: &Path| {
        let p = dir.join("grade.spi1d");
        std::fs::write(&p, "Version 1\nFrom 0.0 1.0\nLength 2\nComponents 1\n{\n0.0\n1.0\n}\n").unwrap();
        p.to_string_lossy().into_owned()
    };
    let with_lut = |src: &str| {
        format!(
            "{}  - !<Look>\n    name: Graded\n    process_space: Studio Working\n    transform: !<FileTransform> {{src: \"{src}\"}}\n",
            config_text(ColorSpace::AcesCg, true)
        )
    };
    let inside_cfg = root.join("inside.ocio");
    std::fs::write(&inside_cfg, with_lut(&lut(&root))).unwrap();
    let outside_cfg = root.join("reaches-out.ocio");
    std::fs::write(&outside_cfg, with_lut(&lut(&outside))).unwrap();
    let mut s = Session { services: std::sync::Arc::new(Rooted(root.clone())), ..Default::default() };
    s.execute("comp.new", json!({"width": 8, "height": 8, "duration": 1})).unwrap();
    let r = s.execute("file.projectSettings", json!({"ocioConfig": inside_cfg.to_string_lossy()})).unwrap();
    assert_eq!(r["ocio"]["loaded"], true, "LUTs inside the folders load: {r}");
    // Refused: an error, and the settings stay as they were.
    let before = s.project.settings.clone();
    let e = s.execute("file.projectSettings", json!({"ocioConfig": outside_cfg.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("FileTransform"), "{e}");
    assert_eq!(s.project.settings, before);
    // Unconfined sessions load it as before.
    let mut u = session();
    let r = u.execute("file.projectSettings", json!({"ocioConfig": outside_cfg.to_string_lossy()})).unwrap();
    assert_eq!(r["ocio"]["loaded"], true, "{r}");
    let _ = std::fs::remove_dir_all(d);
}

/// In the open window an agent's request, and the project it opened, read OCIO configs and their
/// LUTs inside the agent folders only. The person's own projects read any.
#[test]
fn an_agents_project_in_the_window_reads_configs_inside_its_folders_only() {
    let d = tmp("agent-window");
    let (root, outside) = (d.join("root"), d.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let lut = outside.join("grade.spi1d");
    std::fs::write(&lut, "Version 1\nFrom 0.0 1.0\nLength 2\nComponents 1\n{\n0.0\n1.0\n}\n").unwrap();
    let reaches_out = root.join("reaches-out.ocio");
    let look = format!(
        "  - !<Look>\n    name: Graded\n    process_space: Studio Working\n    transform: !<FileTransform> {{src: \"{}\"}}\n",
        lut.to_string_lossy().replace('\\', "/")
    );
    std::fs::write(&reaches_out, config_text(ColorSpace::AcesCg, true) + &look).unwrap();
    let out_cfg = write_config(&outside, "studio.ocio", ColorSpace::Aces2065);
    let save = |config: &str, name: &str| {
        let mut s = session();
        s.execute("file.projectSettings", json!({"ocioConfig": config})).unwrap();
        let path = root.join(name).to_string_lossy().into_owned();
        s.execute("file.saveAs", json!({"path": path})).unwrap();
        path
    };
    let projects = [save(&reaches_out.to_string_lossy(), "lut.ecproj"), save(&out_cfg, "config.ecproj")];
    let folder = root.clone();
    let agent = crate::FootageWrap { source: std::sync::Arc::new(|f| f), recovery: std::sync::Arc::new(move |_| std::sync::Arc::new(Rooted(folder.clone()))) };
    let mut s = Session::default();
    s.prefs.project.default_ocio_config = out_cfg;
    for path in &projects {
        s.agent_footage = Some(agent.clone());
        let r = s.execute("file.open", json!({"path": path})).unwrap();
        assert_eq!(r["ocio"]["loaded"], false, "the agent's request: {r}");
        let before = s.project.settings.clone();
        assert!(s.execute("file.projectSettings", json!({"ocioConfig": null})).is_ok());
        let _ = s.execute("file.projectSettings", json!({"ocioConfig": reaches_out.to_string_lossy()})).unwrap_err();
        assert!(s.undo());
        assert_eq!(s.project.settings, before);
        s.agent_footage = None;
        assert_eq!(s.ocio_status()["loaded"], false, "the agent's project after its request");
        // The person's next projects.
        s.execute("file.newProject", json!({})).unwrap();
        assert_eq!(s.project.settings.working_space, Some(ColorSpace::Aces2065), "the person's default config is read");
        let r = s.execute("file.open", json!({"path": path})).unwrap();
        assert_eq!(r["ocio"]["loaded"], true, "opened by the person: {r}");
    }
    let _ = std::fs::remove_dir_all(d);
}

/// The disk, for a host that can't read OCIO configs (the browser).
struct NoConfigs;
impl crate::Services for NoConfigs {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn reads_ocio_configs(&self) -> bool {
        false
    }
}

/// Where configs can't be read (the browser), choosing one is an error that says so, and a project
/// that stores one opens on the built-in config and is saved with the path as it was.
#[test]
fn a_host_that_reads_no_configs_refuses_one_and_keeps_a_stored_path() {
    let d = tmp("no-configs");
    let cfg = write_config(&d, "studio.ocio", ColorSpace::Aces2065);
    let project = d.join("p.ecproj").to_string_lossy().into_owned();
    let mut desktop = session();
    std::sync::Arc::make_mut(&mut desktop.project).settings.ocio_config = Some("studio.ocio".into());
    std::sync::Arc::make_mut(&mut desktop.project).settings.color_engine = ColorEngine::Ocio;
    std::fs::write(&project, desktop.project.to_json()).unwrap();

    let mut s = Session { services: std::sync::Arc::new(NoConfigs), ..Default::default() };
    let before = s.project.settings.clone();
    for path in [cfg.as_str(), "studio.ocio"] {
        let e = s.execute("file.projectSettings", json!({"ocioConfig": path})).unwrap_err().to_string();
        assert!(e.contains(ocio_project::UNSUPPORTED), "{e}");
    }
    assert_eq!(s.project.settings, before);

    let r = s.execute("file.open", json!({"path": project})).unwrap();
    assert_eq!(r["ocio"]["loaded"], false, "{r}");
    assert!(r["ocio"]["error"].as_str().is_some_and(|e| e.contains(ocio_project::UNSUPPORTED)), "{r}");
    // The form sends the stored value back with every other field.
    s.execute("file.projectSettings", json!({"ocioConfig": "studio.ocio", "linearize": true})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    let saved = effectcraft_project::Project::from_json(&std::fs::read_to_string(&project).unwrap()).unwrap();
    assert_eq!(saved.settings.ocio_config.as_deref(), Some("studio.ocio"), "saved as the desktop wrote it");
    s.execute("file.projectSettings", json!({"ocioConfig": "", "colorEngine": "adobe"})).unwrap();
    assert_eq!(s.project.settings.ocio_config, None);

    // A default config for new projects is not used either, and says why.
    s.prefs.project.default_ocio_config = cfg;
    let r = s.execute("file.newProject", json!({})).unwrap();
    assert!(r["ocioNotice"].as_str().is_some_and(|n| n.contains(ocio_project::UNSUPPORTED)), "{r}");
    assert_eq!(s.project.settings, before);
    let _ = std::fs::remove_dir_all(d);
}

/// A confined session's file service, in memory: every file it holds is inside its folder, and
/// it refuses to read the ones in `denied`.
struct Served {
    root: PathBuf,
    files: std::collections::HashMap<String, Vec<u8>>,
    denied: Vec<String>,
    reads: std::sync::Mutex<Vec<String>>,
}
impl crate::Services for Served {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if self.denied.iter().any(|d| d == path) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"));
        }
        self.reads.lock().unwrap().push(path.to_string());
        self.files.get(path).cloned().ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::PermissionDenied.into())
    }
    fn stamp(&self, path: &str) -> Option<(u64, u128)> {
        self.files.get(path).map(|f| (f.len() as u64, 0))
    }
    fn read_restricted(&self) -> bool {
        true
    }
    fn may_read(&self, path: &str) -> bool {
        Path::new(path).starts_with(&self.root)
    }
}

/// A confined session finds and reads a config's LUTs through its file service: a permitted LUT
/// loads from it, and one it denies makes choosing the config an error that changes nothing.
#[test]
fn a_confined_session_reads_config_luts_through_its_file_service() {
    let root = PathBuf::from(if cfg!(windows) { r"C:\ec-served" } else { "/ec-served" });
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    let with_lut = |src: &str| {
        format!(
            "{}  - !<Look>\n    name: Graded\n    process_space: Studio Working\n    transform: !<FileTransform> {{src: {src}}}\n",
            config_text(ColorSpace::AcesCg, true)
        )
    };
    let lut = b"Version 1\nFrom 0.0 1.0\nLength 2\nComponents 1\n{\n0.0\n1.0\n}\n".to_vec();
    let files = [
        (at("permitted.ocio"), with_lut("permitted.spi1d").into_bytes()),
        (at("permitted.spi1d"), lut.clone()),
        (at("denied.ocio"), with_lut("denied.spi1d").into_bytes()),
        (at("denied.spi1d"), lut),
    ];
    let served =
        std::sync::Arc::new(Served { root: root.clone(), files: files.into_iter().collect(), denied: vec![at("denied.spi1d")], reads: Default::default() });
    let mut s = Session { services: served.clone(), ..Default::default() };
    s.execute("comp.new", json!({"width": 8, "height": 8, "duration": 1})).unwrap();
    let r = s.execute("file.projectSettings", json!({"ocioConfig": at("permitted.ocio")})).unwrap();
    assert_eq!(r["ocio"]["loaded"], true, "{r}");
    assert_eq!(r["ocio"]["unsupportedTransforms"], json!([]), "the LUT was found and read: {r}");
    assert!(served.reads.lock().unwrap().contains(&at("permitted.spi1d")), "read through the service");
    let before = s.project.settings.clone();
    let e = s.execute("file.projectSettings", json!({"ocioConfig": at("denied.ocio"), "bitDepth": 16})).unwrap_err().to_string();
    assert!(e.contains("denied.spi1d"), "{e}");
    assert_eq!(s.project.settings, before, "nothing is committed");
}

#[test]
fn a_template_reports_its_ocio_config_and_resolves_it_from_its_folder() {
    let d = tmp("template");
    write_config(&d, "studio.ocio", ColorSpace::AcesCg);
    let tpl = d.join("tpl.ecproj");
    let mut a = session();
    a.execute("file.saveAs", json!({"path": tpl.to_string_lossy()})).unwrap();
    a.execute("file.projectSettings", json!({"ocioConfig": "studio.ocio"})).unwrap();
    a.execute("file.save", json!({})).unwrap();
    let stored = a.project.settings.ocio_config.clone().unwrap();
    let text = std::fs::read_to_string(&tpl).unwrap().replace(&serde_json::to_string(&stored).unwrap(), "\"studio.ocio\"");
    std::fs::write(&tpl, text).unwrap();
    let mut s = Session::default();
    s.execute("prefs.set", json!({"values": {"project.useTemplate": true, "project.templatePath": tpl.to_string_lossy()}})).unwrap();
    let r = s.execute("file.newProject", json!({})).unwrap();
    assert_eq!((&r["ocio"]["source"], &r["ocio"]["loaded"]), (&json!("project"), &json!(true)), "{r}");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_relative_studio_default_is_never_stored_even_with_the_variable_set() {
    let d = tmp("relative-default");
    let env_cfg = write_config(&d, "env.ocio", ColorSpace::AcesCg);
    let mut s = Session { ocio_env: Some(env_cfg), ..Default::default() };
    s.execute("prefs.set", json!({"key": "project.defaultOcioConfig", "value": "configs/studio.ocio"})).unwrap();
    let r = s.execute("file.newProject", json!({})).unwrap();
    assert!(s.project.settings.ocio_config.is_none(), "{r}");
    assert_eq!(s.project.settings.color_engine, ColorEngine::Ocio, "the variable's config still applies");
    assert!(r["ocioNotice"].as_str().is_some_and(|n| n.contains("relative")), "{r}");
    let _ = std::fs::remove_dir_all(d);
}

/// An `OCIO` variable set to blanks is unset everywhere: the project's config can still be
/// changed, as the status reports the project's own source.
#[test]
fn a_blank_ocio_environment_variable_does_not_lock_the_project_config() {
    let d = tmp("blank-env");
    let (a, b) = (write_config(&d, "a.ocio", ColorSpace::AcesCg), write_config(&d, "b.ocio", ColorSpace::AcesCg));
    let mut s = Session { ocio_env: Some("   ".into()), ..Default::default() };
    s.execute("comp.new", json!({"width": 8, "height": 8, "duration": 1})).unwrap();
    let r = s.execute("file.projectSettings", json!({"ocioConfig": a})).unwrap();
    assert_eq!(r["ocio"]["source"], "project", "{r}");
    s.execute("file.projectSettings", json!({"ocioConfig": b})).unwrap();
    assert_eq!(s.project.settings.ocio_config.as_deref(), Some(b.as_str()));
    let _ = std::fs::remove_dir_all(d);
}

/// [`Rooted`], counting reads of `.ocio` files.
struct Counted(Rooted, std::sync::Arc<std::sync::atomic::AtomicUsize>);
impl crate::Services for Counted {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if path.ends_with(".ocio") {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.0.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.0.write_file(path, data)
    }
    fn stamp(&self, path: &str) -> Option<(u64, u128)> {
        self.0.stamp(path)
    }
    fn read_restricted(&self) -> bool {
        true
    }
    fn may_read(&self, path: &str) -> bool {
        self.0.may_read(path)
    }
}

/// Opening a project in a confined session reads its config once for both the notice and the
/// status it reports, not once for each.
#[test]
fn opening_a_project_reads_its_config_once() {
    use std::sync::atomic::Ordering;
    let d = tmp("read-once");
    // Its working space differs from the project's, so the open also has a notice to give.
    let cfg = write_config(&d, "studio.ocio", ColorSpace::AcesCg);
    let mut s = session();
    s.execute("file.projectSettings", json!({"ocioConfig": cfg})).unwrap();
    let path = d.join("p.ecproj");
    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    std::fs::write(&cfg, config_text(ColorSpace::Aces2065, true)).unwrap();
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut o = Session { services: std::sync::Arc::new(Counted(Rooted(d.clone()), reads.clone())), ..Default::default() };
    let r = o.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!((&r["ocio"]["loaded"], r["ocioNotice"].is_string()), (&json!(true), true), "{r}");
    assert_eq!(reads.load(Ordering::Relaxed), 1, "{r}");
    let _ = std::fs::remove_dir_all(d);
}

/// Choosing a config in a confined session reads it once, for both the check of its working
/// space and the status the command reports.
#[test]
fn choosing_a_config_reads_it_once() {
    use std::sync::atomic::Ordering;
    let d = tmp("choose-once");
    let cfg = write_config(&d, "studio.ocio", ColorSpace::AcesCg);
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut s = Session { services: std::sync::Arc::new(Counted(Rooted(d.clone()), reads.clone())), ..Default::default() };
    s.execute("comp.new", json!({"width": 8, "height": 8, "duration": 1})).unwrap();
    let r = s.execute("file.projectSettings", json!({"ocioConfig": cfg})).unwrap();
    assert_eq!((&r["ocio"]["loaded"], &r["ocio"]["workingSpace"]), (&json!(true), &json!("acescg")), "{r}");
    assert_eq!(reads.load(Ordering::Relaxed), 1, "{r}");
    let _ = std::fs::remove_dir_all(d);
}

/// With a relative default and an `OCIO` variable whose config is missing, a new project says
/// both; the variable's notice once per session, the relative default's every time.
#[test]
fn a_relative_default_is_still_said_when_the_variable_config_is_missing() {
    let d = tmp("relative-missing-env");
    let mut s = Session { ocio_env: Some(d.join("gone.ocio").to_string_lossy().into_owned()), ..Default::default() };
    s.execute("prefs.set", json!({"key": "project.defaultOcioConfig", "value": "configs/studio.ocio"})).unwrap();
    s.drain_events();
    for first in [true, false] {
        let r = s.execute("file.newProject", json!({})).unwrap();
        let notice = r["ocioNotice"].as_str().unwrap_or_default().to_string();
        assert!(notice.contains("relative") && notice.contains("can't be read"), "{r}");
        let said = toasts(&mut s);
        assert!(said.iter().any(|t| t.contains("relative")), "{said:?}");
        assert_eq!(said.iter().any(|t| t.contains("can't be read")), first, "{said:?}");
    }
    let _ = std::fs::remove_dir_all(d);
}

/// A batch that fails is rolled back with the project's OCIO refusal and with the `OCIO`
/// variable's notice still to give (its toast was dropped with the batch's events).
#[test]
fn a_failed_batch_restores_the_ocio_refusal_and_the_variable_notice() {
    let d = tmp("batch-rollback");
    let mut s = Session { ocio_env: Some(d.join("gone.ocio").to_string_lossy().into_owned()), ..Default::default() };
    s.ocio_refused = Some(("ftp://studio/config.ocio".into(), "a URL".into()));
    let steps = json!({"steps": [{"command": "file.newProject"}, {"command": "no.such.command"}]});
    assert!(s.execute("engine.batch", steps).is_err());
    assert_eq!(s.ocio_refused, Some(("ftp://studio/config.ocio".into(), "a URL".into())));
    s.drain_events();
    s.execute("file.newProject", json!({})).unwrap();
    assert!(toasts(&mut s).iter().any(|t| t.contains("can't be read")), "the variable's notice is still given");
    let _ = std::fs::remove_dir_all(d);
}

/// A config path that names a FIFO (a project file can store any path) is refused at once
/// rather than waiting for a writer, and the built-in config stands in.
#[cfg(unix)]
#[test]
fn a_fifo_config_is_refused_without_waiting() {
    let d = tmp("fifo");
    let fifo = d.join("studio.ocio");
    if !std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
        return; // No mkfifo here.
    }
    let path = fifo.to_string_lossy().into_owned();
    let readable = Session::default().ocio_readable();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(matches!(ocio_project::resolve(Some(&path), &readable), ocio_project::Resolved::Unreadable(_)));
    });
    let got = rx.recv_timeout(std::time::Duration::from_secs(10));
    assert_eq!(got, Ok(true), "refused as unreadable, without blocking");
    let _ = std::fs::remove_dir_all(d);
}
