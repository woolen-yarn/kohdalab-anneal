//! Recipe files (`*.anneal.json`): human-editable JSON with a format tag.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::e5ar::Recipe;

pub const FORMAT: &str = "kohdalab-anneal-recipe";
pub const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct RecipeFile {
    format: String,
    version: u32,
    /// Temperature unit of every SP in the file.
    unit: String,
    recipe: Recipe,
}

pub fn save(path: &Path, recipe: &Recipe, unit: &str) -> Result<(), String> {
    let file = RecipeFile {
        format: FORMAT.into(),
        version: VERSION,
        unit: unit.into(),
        recipe: recipe.clone(),
    };
    let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text + "\n").map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn load(path: &Path, expected_unit: &str) -> Result<Recipe, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let file: RecipeFile =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if file.format != FORMAT {
        return Err(format!(
            "{} is not a KohdaLab Anneal recipe",
            path.display()
        ));
    }
    if file.version > VERSION {
        return Err(format!(
            "recipe version {} is newer than this app",
            file.version
        ));
    }
    if file.unit != expected_unit {
        return Err(format!(
            "recipe uses {} but the controller uses {expected_unit}",
            file.unit
        ));
    }
    Ok(file.recipe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.anneal.json");
        let recipe = Recipe {
            name: "RTA 450".into(),
            ..Recipe::default()
        };
        save(&path, &recipe, "°C").unwrap();
        assert_eq!(load(&path, "°C").unwrap(), recipe);
        assert!(load(&path, "°F").is_err());
    }
}
