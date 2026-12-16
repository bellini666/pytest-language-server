//! CLI-related methods for fixture display and tree printing.

use super::types::FixtureDefinition;
use super::FixtureDatabase;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

impl FixtureDatabase {
    /// Compute usage counts for all fixture definitions efficiently.
    fn compute_definition_usage_counts(&self) -> HashMap<(PathBuf, String), usize> {
        let mut counts: HashMap<(PathBuf, String), usize> = HashMap::new();

        // Initialize all definitions with 0 count
        for entry in self.definitions.iter() {
            let fixture_name = entry.key();
            for def in entry.value().iter() {
                counts.insert((def.file_path.clone(), fixture_name.clone()), 0);
            }
        }

        // Cache for resolved definitions
        let mut resolution_cache: HashMap<(PathBuf, String), Option<PathBuf>> = HashMap::new();

        // Pre-compute fixture definition lines per file
        let mut fixture_def_lines: HashMap<PathBuf, HashMap<usize, FixtureDefinition>> =
            HashMap::new();
        for entry in self.definitions.iter() {
            for def in entry.value().iter() {
                fixture_def_lines
                    .entry(def.file_path.clone())
                    .or_default()
                    .insert(def.line, def.clone());
            }
        }

        // Iterate all usages once
        for entry in self.usages.iter() {
            let file_path = entry.key();
            let usages = entry.value();
            let file_def_lines = fixture_def_lines.get(file_path);

            for usage in usages.iter() {
                let fixture_def_at_line = file_def_lines
                    .and_then(|lines| lines.get(&usage.line))
                    .cloned();

                let is_self_referencing = fixture_def_at_line
                    .as_ref()
                    .is_some_and(|def| def.name == usage.name);

                let resolved_def = if is_self_referencing {
                    self.find_closest_definition_excluding(
                        file_path,
                        &usage.name,
                        fixture_def_at_line.as_ref(),
                    )
                } else {
                    let cache_key = (file_path.clone(), usage.name.clone());
                    if let Some(cached) = resolution_cache.get(&cache_key) {
                        cached.as_ref().and_then(|def_path| {
                            self.definitions.get(&usage.name).and_then(|defs| {
                                defs.iter().find(|d| &d.file_path == def_path).cloned()
                            })
                        })
                    } else {
                        let def = self.find_closest_definition(file_path, &usage.name);
                        resolution_cache
                            .insert(cache_key, def.as_ref().map(|d| d.file_path.clone()));
                        def
                    }
                };

                if let Some(def) = resolved_def {
                    let key = (def.file_path.clone(), usage.name.clone());
                    *counts.entry(key).or_insert(0) += 1;
                }
            }
        }

        counts
    }

    /// Print fixtures as a tree structure
    pub fn print_fixtures_tree(&self, root_path: &Path, skip_unused: bool, only_unused: bool) {
        // Collect all files that define fixtures
        let mut file_fixtures: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();

        for entry in self.definitions.iter() {
            let fixture_name = entry.key();
            let definitions = entry.value();

            for def in definitions {
                file_fixtures
                    .entry(def.file_path.clone())
                    .or_default()
                    .insert(fixture_name.clone());
            }
        }

        let mut definition_usage_counts = self.compute_definition_usage_counts();
        let mut used_fixtures = self.compute_used_definitions();

        let mut autouse_fixtures: HashSet<(PathBuf, String)> = HashSet::new();
        for entry in self.definitions.iter() {
            let fixture_name = entry.key();
            for def in entry.value().iter() {
                if def.autouse {
                    autouse_fixtures.insert((def.file_path.clone(), fixture_name.clone()));
                }
            }
        }

        // Remap editable install paths to virtual site-packages paths for display.
        // Only remap files that are outside the workspace (third-party editable installs).
        let mut editable_dirs: HashSet<PathBuf> = HashSet::new();
        {
            let installs = self.editable_install_roots.lock().unwrap();
            let workspace = self.workspace_root.lock().unwrap();
            let mut remapped: Vec<(PathBuf, PathBuf)> = Vec::new();

            for install in installs.iter() {
                // Skip editable installs that overlap with the workspace:
                // - source_root is inside workspace (in-workspace editable)
                // - workspace is inside source_root (project installed editable in its own venv)
                if let Some(ref ws) = *workspace {
                    if install.source_root.starts_with(ws) || ws.starts_with(&install.source_root) {
                        continue;
                    }
                }

                let keys_to_remap: Vec<PathBuf> = file_fixtures
                    .keys()
                    .filter(|p| p.starts_with(&install.source_root))
                    .cloned()
                    .collect();

                for original_path in keys_to_remap {
                    if let Ok(relative) = original_path.strip_prefix(&install.source_root) {
                        let virtual_path = install.site_packages.join(relative);
                        // Build label path from raw package name (dot-separated for namespace packages)
                        let parts: Vec<&str> = install.raw_package_name.split('.').collect();
                        if !parts.is_empty() {
                            let mut label_path = install.site_packages.clone();
                            for part in &parts {
                                label_path = label_path.join(part.replace('-', "_"));
                            }
                            editable_dirs.insert(label_path);
                        }
                        remapped.push((original_path, virtual_path));
                    }
                }
            }

            for (original, virtual_path) in &remapped {
                if let Some(fixtures) = file_fixtures.remove(original) {
                    file_fixtures.insert(virtual_path.clone(), fixtures);
                }
            }

            // Remap usage count keys to match virtual paths
            let mut remapped_counts: Vec<((PathBuf, String), (PathBuf, String))> = Vec::new();
            for (original, virtual_path) in &remapped {
                for key in definition_usage_counts.keys() {
                    if key.0 == *original {
                        remapped_counts.push((key.clone(), (virtual_path.clone(), key.1.clone())));
                    }
                }
            }
            for (old_key, new_key) in remapped_counts {
                if let Some(count) = definition_usage_counts.remove(&old_key) {
                    definition_usage_counts.insert(new_key, count);
                }
            }

            // Remap autouse fixture keys to match virtual paths
            let mut autouse_remapped: Vec<((PathBuf, String), (PathBuf, String))> = Vec::new();
            for (original, virtual_path) in &remapped {
                for key in autouse_fixtures.iter() {
                    if key.0 == *original {
                        autouse_remapped.push((key.clone(), (virtual_path.clone(), key.1.clone())));
                    }
                }
            }
            for (old_key, new_key) in autouse_remapped {
                autouse_fixtures.remove(&old_key);
                autouse_fixtures.insert(new_key);
            }

            let used_remapped: Vec<((PathBuf, String), (PathBuf, String))> = remapped
                .iter()
                .flat_map(|(original, virtual_path)| {
                    used_fixtures
                        .iter()
                        .filter(|key| key.0 == *original)
                        .map(|key| (key.clone(), (virtual_path.clone(), key.1.clone())))
                        .collect::<Vec<_>>()
                })
                .collect();
            for (old_key, new_key) in used_remapped {
                used_fixtures.remove(&old_key);
                used_fixtures.insert(new_key);
            }
        }

        // Build a tree structure from paths
        let mut tree: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        let mut all_paths: BTreeSet<PathBuf> = BTreeSet::new();

        for file_path in file_fixtures.keys() {
            all_paths.insert(file_path.clone());

            let mut current = file_path.as_path();
            while let Some(parent) = current.parent() {
                if parent == root_path || parent.as_os_str().is_empty() {
                    break;
                }
                all_paths.insert(parent.to_path_buf());
                current = parent;
            }
        }

        for path in &all_paths {
            if let Some(parent) = path.parent() {
                if parent != root_path && !parent.as_os_str().is_empty() {
                    tree.entry(parent.to_path_buf())
                        .or_default()
                        .push(path.clone());
                }
            }
        }

        for children in tree.values_mut() {
            children.sort();
        }

        println!("Fixtures tree for: {}", root_path.display());
        println!();

        if file_fixtures.is_empty() {
            println!("No fixtures found in this directory.");
            return;
        }

        let mut top_level: Vec<PathBuf> = all_paths
            .iter()
            .filter(|p| {
                if let Some(parent) = p.parent() {
                    parent == root_path
                } else {
                    false
                }
            })
            .cloned()
            .collect();
        top_level.sort();

        for (i, path) in top_level.iter().enumerate() {
            let is_last = i == top_level.len() - 1;
            self.print_tree_node(
                path,
                &file_fixtures,
                &tree,
                "",
                is_last,
                true,
                &definition_usage_counts,
                skip_unused,
                only_unused,
                &editable_dirs,
                &autouse_fixtures,
                &used_fixtures,
            );
        }
    }

    #[allow(clippy::too_many_arguments, clippy::only_used_in_recursion)]
    fn print_tree_node(
        &self,
        path: &Path,
        file_fixtures: &BTreeMap<PathBuf, BTreeSet<String>>,
        tree: &BTreeMap<PathBuf, Vec<PathBuf>>,
        prefix: &str,
        is_last: bool,
        is_root_level: bool,
        definition_usage_counts: &HashMap<(PathBuf, String), usize>,
        skip_unused: bool,
        only_unused: bool,
        editable_dirs: &HashSet<PathBuf>,
        autouse_fixtures: &HashSet<(PathBuf, String)>,
        used_fixtures: &HashSet<(PathBuf, String)>,
    ) {
        use colored::Colorize;

        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");

        let connector = if is_root_level {
            ""
        } else if is_last {
            "└── "
        } else {
            "├── "
        };

        if file_fixtures.contains_key(path) {
            if let Some(fixtures) = file_fixtures.get(path) {
                let fixture_vec: Vec<_> = fixtures
                    .iter()
                    .filter(|fixture_name| {
                        let key = (path.to_path_buf(), (*fixture_name).clone());
                        let is_used = used_fixtures.contains(&key);
                        if only_unused {
                            !is_used
                        } else if skip_unused {
                            is_used
                        } else {
                            true
                        }
                    })
                    .collect();

                if fixture_vec.is_empty() {
                    return;
                }

                let file_display = name.to_string().cyan().bold();
                println!(
                    "{}{}{} ({} fixtures)",
                    prefix,
                    connector,
                    file_display,
                    fixture_vec.len()
                );

                let new_prefix = if is_root_level {
                    "".to_string()
                } else {
                    format!("{}{}", prefix, if is_last { "    " } else { "│   " })
                };

                for (j, fixture_name) in fixture_vec.iter().enumerate() {
                    let is_last_fixture = j == fixture_vec.len() - 1;
                    let fixture_connector = if is_last_fixture {
                        "└── "
                    } else {
                        "├── "
                    };

                    let usage_count = definition_usage_counts
                        .get(&(path.to_path_buf(), (*fixture_name).clone()))
                        .copied()
                        .unwrap_or(0);

                    let is_autouse =
                        autouse_fixtures.contains(&(path.to_path_buf(), (*fixture_name).clone()));

                    let is_used =
                        used_fixtures.contains(&(path.to_path_buf(), (*fixture_name).clone()));

                    let fixture_display = if !is_used {
                        fixture_name.to_string().dimmed()
                    } else if is_autouse && usage_count == 0 {
                        fixture_name.to_string().cyan()
                    } else {
                        fixture_name.to_string().green()
                    };

                    let usage_info = if !is_used && is_autouse {
                        format!("{}, {}", "unused".dimmed(), "autouse=True".cyan())
                    } else if !is_used {
                        "unused".dimmed().to_string()
                    } else if is_autouse && usage_count == 0 {
                        "autouse=True".cyan().to_string()
                    } else if is_autouse {
                        format!(
                            "{}, {}",
                            if usage_count == 1 {
                                "used 1 time".yellow().to_string()
                            } else {
                                format!("used {} times", usage_count).yellow().to_string()
                            },
                            "autouse=True".cyan()
                        )
                    } else if usage_count == 0 {
                        "used".yellow().to_string()
                    } else if usage_count == 1 {
                        format!("{}", "used 1 time".yellow())
                    } else {
                        format!("{}", format!("used {} times", usage_count).yellow())
                    };

                    println!(
                        "{}{}{} ({})",
                        new_prefix, fixture_connector, fixture_display, usage_info
                    );
                }
            } else {
                println!("{}{}{}", prefix, connector, name);
            }
        } else if let Some(children) = tree.get(path) {
            let has_visible_children = children.iter().any(|child| {
                Self::has_visible_fixtures(
                    child,
                    file_fixtures,
                    tree,
                    skip_unused,
                    only_unused,
                    used_fixtures,
                )
            });

            if !has_visible_children {
                return;
            }

            let dir_label = if editable_dirs.contains(path) {
                format!("{}/ (editable install)", name)
            } else {
                format!("{}/", name)
            };
            let dir_display = dir_label.blue().bold();
            println!("{}{}{}", prefix, connector, dir_display);

            let new_prefix = if is_root_level {
                "".to_string()
            } else {
                format!("{}{}", prefix, if is_last { "    " } else { "│   " })
            };

            for (j, child) in children.iter().enumerate() {
                let is_last_child = j == children.len() - 1;
                self.print_tree_node(
                    child,
                    file_fixtures,
                    tree,
                    &new_prefix,
                    is_last_child,
                    false,
                    definition_usage_counts,
                    skip_unused,
                    only_unused,
                    editable_dirs,
                    autouse_fixtures,
                    used_fixtures,
                );
            }
        }
    }

    fn has_visible_fixtures(
        path: &Path,
        file_fixtures: &BTreeMap<PathBuf, BTreeSet<String>>,
        tree: &BTreeMap<PathBuf, Vec<PathBuf>>,
        skip_unused: bool,
        only_unused: bool,
        used_fixtures: &HashSet<(PathBuf, String)>,
    ) -> bool {
        if file_fixtures.contains_key(path) {
            if let Some(fixtures) = file_fixtures.get(path) {
                return fixtures.iter().any(|fixture_name| {
                    let key = (path.to_path_buf(), fixture_name.clone());
                    let is_used = used_fixtures.contains(&key);
                    if only_unused {
                        !is_used
                    } else if skip_unused {
                        is_used
                    } else {
                        true
                    }
                });
            }
            false
        } else if let Some(children) = tree.get(path) {
            children.iter().any(|child| {
                Self::has_visible_fixtures(
                    child,
                    file_fixtures,
                    tree,
                    skip_unused,
                    only_unused,
                    used_fixtures,
                )
            })
        } else {
            false
        }
    }

    /// Returns the `(file, name)` of every definition some test module can reach at runtime.
    ///
    /// Every request, direct or transitive, is resolved from the test module, because pytest
    /// resolves a fixture's dependencies in the scope of the requesting test, not of the file
    /// defining the fixture.
    fn compute_used_definitions(&self) -> HashSet<(PathBuf, String)> {
        let site_packages = self.site_packages_paths.lock().unwrap().clone();
        let is_test_module = |path: &Path| {
            let is_test_name = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                (n.starts_with("test_") && n.ends_with(".py")) || n.ends_with("_test.py")
            });
            is_test_name && !site_packages.iter().any(|sp| path.starts_with(sp))
        };

        let mut defs_by_file: HashMap<PathBuf, Vec<FixtureDefinition>> = HashMap::new();
        let mut autouse_defs: Vec<FixtureDefinition> = Vec::new();
        let mut plugin_requested: HashSet<String> = HashSet::new();
        for entry in self.definitions.iter() {
            for def in entry.value() {
                defs_by_file
                    .entry(def.file_path.clone())
                    .or_default()
                    .push(def.clone());
                if def.autouse {
                    autouse_defs.push(def.clone());
                }
                if def.is_third_party {
                    plugin_requested.extend(def.dependencies.iter().cloned());
                }
            }
        }

        // A plugin-requested name defined only in site-packages can only reach third-party
        // definitions, which are never reported, so walking it per test module is wasted.
        plugin_requested.retain(|name| {
            self.definitions
                .get(name)
                .is_some_and(|defs| defs.iter().any(|d| !d.is_third_party))
        });

        let mut test_modules: BTreeSet<PathBuf> = self
            .usages
            .iter()
            .map(|e| e.key().clone())
            .chain(
                self.dynamic_fixture_requests
                    .iter()
                    .map(|e| e.key().clone()),
            )
            .filter(|p| is_test_module(p))
            .collect();
        test_modules.extend(defs_by_file.keys().filter(|p| is_test_module(p)).cloned());

        let mut used: HashSet<(PathBuf, String)> = HashSet::new();
        let mut scope_cache: HashMap<(PathBuf, String), Option<FixtureDefinition>> = HashMap::new();
        let mut autouse_visibility: HashMap<(Option<PathBuf>, PathBuf, usize), bool> =
            HashMap::new();
        let no_defs = Vec::new();

        for test_module in &test_modules {
            let module_defs = defs_by_file.get(test_module).unwrap_or(&no_defs);

            let mut roots: Vec<String> = Vec::new();
            if let Some(usages) = self.usages.get(test_module) {
                roots.extend(
                    usages
                        .iter()
                        .filter(|u| {
                            !module_defs
                                .iter()
                                .any(|d| (d.line..=d.end_line.max(d.line)).contains(&u.line))
                        })
                        .map(|u| u.name.clone()),
                );
            }

            if let Some(names) = self.dynamic_fixture_requests.get(test_module) {
                roots.extend(names.iter().cloned());
            }

            let mut dir = test_module.parent();
            while let Some(d) = dir {
                if let Some(names) = self.dynamic_fixture_requests.get(&d.join("conftest.py")) {
                    roots.extend(names.iter().cloned());
                }
                dir = d.parent();
            }

            roots.extend(plugin_requested.iter().cloned());

            let scope_dir = test_module.parent().map(Path::to_path_buf);
            roots.extend(
                autouse_defs
                    .iter()
                    .filter(|autouse| {
                        if autouse.file_path == *test_module {
                            return true;
                        }
                        *autouse_visibility
                            .entry((scope_dir.clone(), autouse.file_path.clone(), autouse.line))
                            .or_insert_with(|| {
                                self.find_closest_definition_with_filter(
                                    test_module,
                                    &autouse.name,
                                    |d| d == *autouse,
                                )
                                .is_some()
                            })
                    })
                    .map(|d| d.name.clone()),
            );

            let mut resolve =
                |name: &str, excluded: &[FixtureDefinition]| -> Vec<FixtureDefinition> {
                    if !excluded.is_empty() {
                        return self
                            .find_closest_definition_with_filter(test_module, name, |d| {
                                !excluded.contains(d)
                            })
                            .into_iter()
                            .collect();
                    }

                    // Same-named fixtures in one test module can be class-level overrides, each
                    // seen only by its class's tests, so every one of them is followed.
                    let in_module: Vec<FixtureDefinition> = module_defs
                        .iter()
                        .filter(|d| d.name == name)
                        .cloned()
                        .collect();
                    if !in_module.is_empty() {
                        return in_module;
                    }

                    let Some(dir) = test_module.parent() else {
                        return Vec::new();
                    };
                    scope_cache
                        .entry((dir.to_path_buf(), name.to_string()))
                        .or_insert_with(|| self.find_closest_definition(test_module, name))
                        .clone()
                        .into_iter()
                        .collect()
                };

            let mut queue: Vec<(FixtureDefinition, Vec<FixtureDefinition>)> = roots
                .iter()
                .flat_map(|name| resolve(name, &[]))
                .map(|def| (def, Vec::new()))
                .collect();

            let mut visited: HashSet<(PathBuf, usize, String)> = HashSet::new();
            let mut files_with_reached_defs: HashSet<PathBuf> = HashSet::new();
            while let Some((def, chain)) = queue.pop() {
                if !visited.insert((def.file_path.clone(), def.line, def.name.clone())) {
                    continue;
                }
                used.insert((def.file_path.clone(), def.name.clone()));

                if files_with_reached_defs.insert(def.file_path.clone()) {
                    let names = self
                        .dynamic_fixture_requests
                        .get(&def.file_path)
                        .map(|names| names.clone())
                        .unwrap_or_default();
                    for name in &names {
                        queue.extend(resolve(name, &[]).into_iter().map(|d| (d, Vec::new())));
                    }
                }

                for dep in &def.dependencies {
                    let dep_chain = if *dep == def.name {
                        let mut c = chain.clone();
                        c.push(def.clone());
                        c
                    } else {
                        Vec::new()
                    };
                    for dep_def in resolve(dep, &dep_chain) {
                        queue.push((dep_def, dep_chain.clone()));
                    }
                }
            }
        }

        used
    }

    /// Get all fixtures no test module can reach at runtime, autouse ones included.
    /// Returns a vector of (file_path, fixture_name) tuples sorted by path then name.
    /// Excludes third-party fixtures from site-packages.
    pub fn get_unused_fixtures(&self) -> Vec<(PathBuf, String)> {
        let used = self.compute_used_definitions();
        let mut unused: Vec<(PathBuf, String)> = Vec::new();

        for entry in self.definitions.iter() {
            for def in entry.value().iter() {
                let key = (def.file_path.clone(), entry.key().clone());
                if !def.is_third_party && !used.contains(&key) {
                    unused.push(key);
                }
            }
        }

        unused.sort();
        unused.dedup();
        unused
    }
}
