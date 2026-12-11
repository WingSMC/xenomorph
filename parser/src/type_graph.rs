use serde::Serialize;
use std::collections::{
    BTreeMap,
    BTreeSet,
};
use std::fmt::Write as _;
use xenomorph_common::module::XenoRegistry;
use xenomorph_common::parser::Declaration;
use xenomorph_common::semantic::declaration_dependencies;

use crate::graph::{
    format_graph_diagnostic,
    path_for_output,
};

pub fn run_type_graph(json: bool) {
    let registry = match XenoRegistry::load_workspace(false) {
        Ok(registry) => registry,
        Err(diagnostics) => {
            for diagnostic in diagnostics {
                eprintln!("{}", format_graph_diagnostic(&diagnostic));
            }
            std::process::exit(1);
        }
    };
    let graph = TypeGraph::from_registry(&registry);

    if json {
        match serde_json::to_writer_pretty(std::io::stdout().lock(), &graph) {
            Ok(()) => println!(),
            Err(error) => {
                eprintln!("Failed to serialize type graph: {error}");
                drop(registry);
                std::process::exit(1);
            }
        }
    } else {
        print!("{}", graph.to_cli_string());
    }
}

/// A type node. Built-in and plugin types have no `module`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TypeGraphNode {
    name: String,
    module: Option<String>,
    absolute_path: Option<String>,
    line: u32,
    column: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
struct TypeGraphEdge {
    dependent: String,
    dependency: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TypeGraph {
    schema_version: u32,
    workspace_root: String,
    types: Vec<TypeGraphNode>,
    dependencies: Vec<TypeGraphEdge>,
}

impl TypeGraph {
    fn from_registry(registry: &XenoRegistry) -> Self {
        let cache = registry.module_cache.read().unwrap();
        let mut types = BTreeMap::new();
        let mut dependencies = BTreeSet::new();

        for module in cache.values() {
            let module = module.read().unwrap();
            let source = module.borrow_source();
            for info in module.borrow_declarations().values() {
                types.insert(
                    info.name.clone(),
                    TypeGraphNode {
                        name: info.name.clone(),
                        module: Some(info.module_path.clone()),
                        absolute_path: Some(path_for_output(&info.abs_path)),
                        line: info.line,
                        column: info.column,
                    },
                );
            }
            for declaration in module.borrow_ast() {
                let Declaration::Type { name, .. } = declaration else {
                    continue;
                };
                let dependent = name.text(source);
                dependencies.extend(
                    declaration_dependencies(declaration, source)
                        .into_iter()
                        .filter(|dependency| dependency != dependent)
                        .map(|dependency| TypeGraphEdge {
                            dependent: dependent.to_string(),
                            dependency,
                        }),
                );
            }
        }

        for edge in &dependencies {
            types
                .entry(edge.dependency.clone())
                .or_insert_with(|| TypeGraphNode {
                    name: edge.dependency.clone(),
                    module: None,
                    absolute_path: None,
                    line: 0,
                    column: 0,
                });
        }

        Self {
            schema_version: 1,
            workspace_root: path_for_output(&registry.root),
            types: types.into_values().collect(),
            dependencies: dependencies.into_iter().collect(),
        }
    }

    fn to_cli_string(&self) -> String {
        let mut output = String::new();
        let _ = writeln!(output, "Workspace: {}", self.workspace_root);
        let _ = writeln!(
            output,
            "Graph: {} type(s), {} dependency edge(s)",
            self.types.len(),
            self.dependencies.len()
        );

        for node in self.types.iter().filter(|node| node.module.is_some()) {
            let _ = writeln!(
                output,
                "\n{} ({})",
                node.name,
                node.module.as_deref().unwrap_or_default()
            );
            let uses = self
                .dependencies
                .iter()
                .filter(|edge| edge.dependent == node.name)
                .map(|edge| edge.dependency.as_str())
                .collect::<Vec<_>>();
            if uses.is_empty() {
                let _ = writeln!(output, "  -> (none)");
            }
            for dependency in uses {
                let _ = writeln!(output, "  -> {dependency}");
            }
        }

        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_graph() -> TypeGraph {
        TypeGraph {
            schema_version: 1,
            workspace_root: "/workspace".to_string(),
            types: vec![
                TypeGraphNode {
                    name: "User".to_string(),
                    module: Some("index".to_string()),
                    absolute_path: Some("/workspace/index.xen".to_string()),
                    line: 2,
                    column: 5,
                },
                TypeGraphNode {
                    name: "string".to_string(),
                    module: None,
                    absolute_path: None,
                    line: 0,
                    column: 0,
                },
            ],
            dependencies: vec![TypeGraphEdge {
                dependent: "User".to_string(),
                dependency: "string".to_string(),
            }],
        }
    }

    #[test]
    fn cli_output_lists_workspace_types_and_their_dependencies() {
        assert_eq!(
            sample_graph().to_cli_string(),
            "Workspace: /workspace\nGraph: 2 type(s), 1 dependency edge(s)\n\nUser (index)\n  -> string\n"
        );
    }

    #[test]
    fn json_output_uses_a_versioned_camel_case_contract() {
        let value = serde_json::to_value(sample_graph()).expect("graph should serialize");

        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["types"][0]["absolutePath"], "/workspace/index.xen");
        assert_eq!(value["types"][1]["module"], serde_json::Value::Null);
        assert_eq!(value["dependencies"][0]["dependent"], "User");
        assert_eq!(value["dependencies"][0]["dependency"], "string");
    }
}
