use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::paths::AppPaths;

#[derive(Debug, Clone)]
pub struct CustomCommand {
    pub name: String,
    pub template: String,
    pub source_path: PathBuf,
}

impl CustomCommand {
    pub fn expand(&self, args: &str) -> String {
        let trimmed_args = args.trim();
        if self.template.contains("$ARGUMENTS") {
            self.template.replace("$ARGUMENTS", trimmed_args)
        } else if trimmed_args.is_empty() {
            self.template.clone()
        } else {
            format!("{}\n\nArguments:\n{}", self.template, trimmed_args)
        }
    }
}

#[derive(Debug, Clone)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub skill_file: PathBuf,
}

/// Loads custom slash commands (`*.md`) from `~/.config/manta/commands/` and
/// `<workspace>/.manta/commands/` (plus legacy `.rustcode/commands/`). Project commands override global ones.
pub fn load_custom_commands(
    paths: &AppPaths,
    workspace_root: &Path,
) -> HashMap<String, CustomCommand> {
    let mut commands = HashMap::new();
    let real_ws = std::fs::canonicalize(workspace_root).ok();
    let dirs = [
        (paths.config_dir.join("commands"), false),
        (workspace_root.join(".rustcode").join("commands"), true),
        (workspace_root.join(".manta").join("commands"), true),
    ];

    for (dir, require_inside_ws) in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            if require_inside_ws {
                let Ok(real) = std::fs::canonicalize(&path) else {
                    continue;
                };
                if !real_ws.as_ref().is_some_and(|w| real.starts_with(w)) {
                    continue;
                }
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(template) = std::fs::read_to_string(&path) else {
                continue;
            };
            let name = stem.to_ascii_lowercase();
            commands.insert(
                name.clone(),
                CustomCommand {
                    name,
                    template: template.trim().to_string(),
                    source_path: path,
                },
            );
        }
    }

    commands
}

/// Discovers skills (`*/SKILL.md`) in `~/.config/manta/skills/` and
/// `<workspace>/.manta/skills/` (plus legacy `.rustcode/skills/`).
pub fn discover_skills(paths: &AppPaths, workspace_root: &Path) -> Vec<SkillSummary> {
    let mut by_name: HashMap<String, SkillSummary> = HashMap::new();
    let real_ws = std::fs::canonicalize(workspace_root).ok();
    let dirs = [
        (paths.config_dir.join("skills"), false),
        (workspace_root.join(".rustcode").join("skills"), true),
        (workspace_root.join(".manta").join("skills"), true),
    ];

    for (dir, require_inside_ws) in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let skill_dir = entry.path();
            if !skill_dir.is_dir() {
                continue;
            }
            let skill_file = skill_dir.join("SKILL.md");
            if !skill_file.is_file() {
                continue;
            }
            if require_inside_ws {
                let Ok(real) = std::fs::canonicalize(&skill_file) else {
                    continue;
                };
                if !real_ws.as_ref().is_some_and(|w| real.starts_with(w)) {
                    continue;
                }
            }
            let Ok(content) = std::fs::read_to_string(&skill_file) else {
                continue;
            };
            let fallback_name = skill_dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "skill".to_string());

            let (name, description) = parse_skill_frontmatter(&content, &fallback_name);
            by_name.insert(
                name.clone(),
                SkillSummary {
                    name,
                    description,
                    skill_file,
                },
            );
        }
    }

    let mut list: Vec<SkillSummary> = by_name.into_values().collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}

pub fn format_skills_prompt_section(skills: &[SkillSummary]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "# Available Skills\nWhen a task matches a skill below, read its SKILL.md using `read_skill` with the skill's name before proceeding:\n",
    );
    for s in skills {
        out.push_str(&format!("- **{}**: {}\n", s.name, s.description));
    }
    out
}

fn parse_skill_frontmatter(content: &str, fallback_name: &str) -> (String, String) {
    let normalized = content
        .strip_prefix('\u{feff}')
        .unwrap_or(content)
        .replace("\r\n", "\n");
    let mut name = fallback_name.to_string();
    let mut description = String::new();
    let mut body: &str = &normalized;

    let mut lines = normalized.lines();
    if lines.next().map(str::trim) == Some("---") {
        let mut fm_lines = Vec::new();
        let mut closed = false;
        let mut consumed_bytes = 0usize;
        if let Some(first_nl) = normalized.find('\n') {
            consumed_bytes = first_nl + 1;
            let rest = &normalized[consumed_bytes..];
            for line in rest.split_inclusive('\n') {
                consumed_bytes += line.len();
                if line.trim() == "---" {
                    closed = true;
                    break;
                }
                fm_lines.push(line.trim_end_matches('\n'));
            }
        }
        if closed {
            body = &normalized[consumed_bytes..];
            let mut in_desc_block = false;
            let mut desc_parts: Vec<String> = Vec::new();
            for line in fm_lines {
                if in_desc_block {
                    if line.starts_with(' ') || line.starts_with('\t') {
                        let part = line.trim();
                        if !part.is_empty() {
                            desc_parts.push(part.to_string());
                        }
                        continue;
                    }
                    in_desc_block = false;
                }
                if let Some(v) = line.strip_prefix("name:") {
                    let cleaned = v.trim().trim_matches(['"', '\'']);
                    if !cleaned.is_empty() {
                        name = cleaned.to_string();
                    }
                } else if let Some(v) = line.strip_prefix("description:") {
                    let trimmed = v.trim();
                    if matches!(trimmed, ">" | "|" | ">-" | "|-") {
                        in_desc_block = true;
                        desc_parts.clear();
                    } else {
                        let cleaned = trimmed.trim_matches(['"', '\'']);
                        if !cleaned.is_empty() {
                            description = cleaned.to_string();
                        }
                    }
                }
            }
            if !desc_parts.is_empty() {
                description = desc_parts.join(" ");
            }
        }
    }

    if description.is_empty() {
        description = body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && *l != "---" && !l.starts_with('#'))
            .unwrap_or("Custom skill instructions")
            .to_string();
    }

    (name, description)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yaml_folded_multiline_skill_description() {
        let md = "---\nname: ponytail\ndescription: >\n  Lazy senior dev mode:\n  the smallest working change.\nlicense: MIT\n---\n\n# Ponytail\n";
        let (name, desc) = parse_skill_frontmatter(md, "fallback");
        assert_eq!(name, "ponytail");
        assert_eq!(desc, "Lazy senior dev mode: the smallest working change.");
    }
}
