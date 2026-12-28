//! The `action.yml` of an action.

use std::collections::BTreeMap;

use serde::Deserialize;
use thiserror::Error;

/// The programs of a JavaScript action, as paths in its directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub pre: Option<String>,
    /// Whether `pre` runs. `None` is always.
    pub pre_if: Option<String>,
    pub main: String,
    pub post: Option<String>,
    /// Whether `post` runs. `None` is always.
    pub post_if: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Input {
    /// May hold expressions.
    #[serde(default)]
    pub default: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub inputs: BTreeMap<String, Input>,
    pub node: Node,
}

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("cannot read `action.yml`: {0}")]
    Yaml(#[from] Box<serde_saphyr::Error>),
    #[error("actions that run with {0:?} are not supported yet")]
    Unsupported(String),
    #[error("`action.yml` has no `runs.main`")]
    NoMain,
}

#[derive(Deserialize)]
struct RawManifest {
    #[serde(default)]
    inputs: BTreeMap<String, Option<Input>>,
    runs: RawRuns,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct RawRuns {
    using: String,
    pre: Option<String>,
    pre_if: Option<String>,
    main: Option<String>,
    post: Option<String>,
    post_if: Option<String>,
}

impl Manifest {
    pub(super) fn parse(text: &str) -> Result<Self, ManifestError> {
        let raw: RawManifest = serde_saphyr::from_str(text).map_err(Box::new)?;
        let runs = raw.runs;
        // Like Forgejo, the version is left to the `node` of the job.
        if !matches!(
            runs.using.as_str(),
            "node12" | "node16" | "node20" | "node24"
        ) {
            return Err(ManifestError::Unsupported(runs.using));
        }
        let inputs = raw
            .inputs
            .into_iter()
            .map(|(name, input)| (name, input.unwrap_or_default()))
            .collect();
        Ok(Self {
            inputs,
            node: Node {
                pre: runs.pre,
                pre_if: runs.pre_if,
                main: runs.main.ok_or(ManifestError::NoMain)?,
                post: runs.post,
                post_if: runs.post_if,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_javascript_action() {
        let manifest = Manifest::parse(
            r"
name: Checkout
inputs:
  token: { default: '${{ github.token }}', required: false }
  depth: { default: 1 }
  path:
runs:
  using: node20
  main: dist/index.js
  post: dist/index.js
  post-if: success()
",
        )
        .unwrap();
        assert_eq!(
            manifest.inputs["token"].default.as_deref(),
            Some("${{ github.token }}")
        );
        assert_eq!(manifest.inputs["depth"].default.as_deref(), Some("1"));
        assert_eq!(manifest.inputs["path"], Input::default());
        assert_eq!(manifest.node.main, "dist/index.js");
        assert_eq!(manifest.node.pre, None);
        assert_eq!(manifest.node.post_if.as_deref(), Some("success()"));
    }

    #[test]
    fn refuses_other_actions() {
        for using in ["composite", "docker"] {
            let manifest = format!("runs: {{ using: {using} }}");
            assert!(matches!(
                Manifest::parse(&manifest),
                Err(ManifestError::Unsupported(_))
            ));
        }
        assert!(matches!(
            Manifest::parse("runs: { using: node20 }"),
            Err(ManifestError::NoMain)
        ));
        assert!(matches!(
            Manifest::parse("name: x"),
            Err(ManifestError::Yaml(_))
        ));
    }
}
