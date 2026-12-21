//! What the record itself is made of.
//!
//! The label still shows whatever you are playing. A pressing changes the
//! disc around it: classic black, translucent ruby, bone, a custom colour
//! somebody mixed themselves.

use crate::support::json::Json;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Pressing {
    pub id: String,
    pub name: String,
    /// The vinyl compound.
    pub color: [f32; 3],
    /// Translucent stock catches light through its edge instead of
    /// swallowing it, which is most of what separates clear vinyl from black.
    pub translucent: bool,
    /// A label image that overrides the album art. Rare, and only sensible
    /// for a pressing meant to be looked at rather than listened to.
    pub label: Option<PathBuf>,
}

fn make(id: &str, name: &str, color: [f32; 3], translucent: bool) -> Pressing {
    Pressing { id: id.into(), name: name.into(), color, translucent, label: None }
}

pub fn black() -> Pressing {
    make("black", "Classic Black", [0.030, 0.029, 0.032], false)
}

pub fn built_in() -> Vec<Pressing> {
    vec![
        black(),
        make("clear", "Clear", [0.70, 0.72, 0.74], true),
        make("ruby", "Ruby", [0.46, 0.055, 0.080], true),
        make("sea-glass", "Sea Glass", [0.10, 0.36, 0.33], true),
        make("bone", "Bone", [0.82, 0.78, 0.68], false),
        make("ember", "Ember", [0.68, 0.30, 0.055], true),
    ]
}

/// `~/Library/Application Support/Spindle/<name>`, created if need be.
pub fn support_dir(name: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join("Library/Application Support/Spindle").join(name);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Loads pressings from disk so people can add their own.
///
/// Deliberately a folder rather than a download. A hosted gallery would mean
/// somebody paying for a server forever and an app that phones home. A
/// folder costs nothing, works offline, and a git repository cloned into it
/// does the job of a shared gallery with no infrastructure at all.
pub fn all() -> Vec<Pressing> {
    let mut list = built_in();
    list.extend(custom());
    list
}

pub fn find(id: &str) -> Pressing {
    all().into_iter().find(|p| p.id == id).unwrap_or_else(black)
}

/// Every `*.json` in the folder, skipping any that will not parse: one bad
/// hand-edited record should not take the wallpaper down with it.
fn custom() -> Vec<Pressing> {
    let Some(dir) = support_dir("Records") else { return vec![] };
    let Ok(entries) = std::fs::read_dir(&dir) else { return vec![] };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")))
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|path| {
            let stem = path.file_stem()?.to_string_lossy().to_string();
            let loaded = std::fs::read_to_string(path).ok().and_then(|t| Json::parse(&t)).and_then(|json| {
                let color = hex(json.str("color")?)?;
                let label = json.str("label").map(|n| dir.join(n)).filter(|p| p.exists());
                Some(Pressing {
                    id: format!("custom:{stem}"),
                    name: json.str("name").unwrap_or(&stem).to_string(),
                    color,
                    translucent: json.bool("translucent").unwrap_or(false),
                    label,
                })
            });
            if loaded.is_none() {
                crate::log::warn(&format!("ignoring {}: not a pressing", path.display()));
            }
            loaded
        })
        .collect()
}

/// `#rrggbb`, or `#abc` since people write it.
pub fn hex(text: &str) -> Option<[f32; 3]> {
    let t = text.trim().trim_start_matches('#');
    let t: String = if t.len() == 3 { t.chars().flat_map(|c| [c, c]).collect() } else { t.to_string() };
    if t.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(&t, 16).ok()?;
    Some([((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0])
}

/// Explain the format in the folder itself, where someone opening it will
/// actually read it. Written once; never overwritten.
pub fn install_guide() {
    let Some(dir) = support_dir("Records") else { return };
    let guide = dir.join("README.md");
    if guide.exists() {
        return;
    }
    let _ = std::fs::write(guide, GUIDE);
}

const GUIDE: &str = r##"# Records

Drop a `.json` file in this folder and Spindle offers it as a pressing.
The label still shows whatever you are playing; a pressing changes the
disc around it.

`midnight.json`

```json
{
  "name": "Midnight Blue",
  "color": "#1b2a6b",
  "translucent": true
}
```

| Field | |
| --- | --- |
| `color` | required, `#rrggbb` |
| `name` | optional, defaults to the file name |
| `translucent` | optional, `false` by default. Translucent stock catches light through its edge |
| `label` | optional, an image file beside the json. Replaces the album art on the label |

Changes appear next time Spindle starts.

To share a set of pressings, put this folder in a git repository.
Anyone can clone it here, and nobody has to run a server.
"##;
