// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `action.yml` of an action.

use std::collections::BTreeMap;

use serde::Deserialize;
use thiserror::Error;

use crate::{
    action::{Image, uses::is_inside},
    workflow::{RawStep, Step, WorkflowError},
};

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

/// The steps of a composite action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composite {
    pub steps: Vec<Step>,
    /// May hold expressions, which see the steps.
    pub outputs: BTreeMap<String, String>,
}

/// Where the image of a Docker action comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Image(Image),
    /// The path of a `Dockerfile` in the directory of the action.
    Dockerfile(String),
}

/// The container of a Docker action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    pub image: Source,
    /// Runs instead of the entrypoint of the image.
    pub entrypoint: Option<String>,
    /// May hold expressions, which see the inputs.
    pub args: Vec<String>,
    /// May hold expressions too.
    pub env: BTreeMap<String, String>,
    /// An entrypoint that runs before the steps of the job.
    pub pre: Option<String>,
    pub pre_if: Option<String>,
    /// An entrypoint that runs after them.
    pub post: Option<String>,
    pub post_if: Option<String>,
}

/// What an action runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runs {
    Node(Node),
    Composite(Composite),
    Container(Container),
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
    pub runs: Runs,
}

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("cannot read `action.yml`: {0}")]
    Yaml(#[from] Box<serde_saphyr::Error>),
    #[error("actions that run with {0:?} are not supported yet")]
    Unsupported(String),
    #[error("`action.yml` has no `runs.image` that can be used")]
    NoImage,
    #[error("`action.yml` has no `runs.main`")]
    NoMain,
    #[error("in `action.yml`: {0}")]
    Step(#[from] WorkflowError),
}

#[derive(Deserialize)]
struct RawManifest {
    #[serde(default)]
    inputs: BTreeMap<String, Option<Input>>,
    #[serde(default)]
    outputs: BTreeMap<String, RawOutput>,
    runs: RawRuns,
}

#[derive(Deserialize)]
struct RawOutput {
    /// Only composite actions set it.
    value: Option<String>,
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
    #[serde(default)]
    steps: Vec<RawStep>,
    image: Option<String>,
    entrypoint: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(rename = "pre-entrypoint")]
    pre_entrypoint: Option<String>,
    #[serde(rename = "post-entrypoint")]
    post_entrypoint: Option<String>,
}

fn container(runs: RawRuns) -> Result<Runs, ManifestError> {
    let image = runs.image.ok_or(ManifestError::NoImage)?;
    let source = if image.starts_with("docker://") {
        Image::parse(&image).map(Source::Image)
    } else {
        let path = image.strip_prefix("./").unwrap_or(&image);
        is_inside(path).then(|| Source::Dockerfile(path.to_owned()))
    };
    Ok(Runs::Container(Container {
        image: source.ok_or(ManifestError::NoImage)?,
        entrypoint: runs.entrypoint,
        args: runs.args,
        env: runs.env,
        pre: runs.pre_entrypoint,
        pre_if: runs.pre_if,
        post: runs.post_entrypoint,
        post_if: runs.post_if,
    }))
}

impl Manifest {
    /// Reads the content of an `action.yml`.
    ///
    /// # Errors
    ///
    /// Fails if it cannot be read or asks for something that is not supported.
    pub fn parse(text: &str) -> Result<Self, ManifestError> {
        let raw: RawManifest = serde_saphyr::from_str(text).map_err(Box::new)?;
        let runs = raw.runs;
        let runs = match runs.using.as_str() {
            // Like Forgejo, the version is left to the `node` of the job.
            "node12" | "node16" | "node20" | "node24" => Runs::Node(Node {
                pre: runs.pre,
                pre_if: runs.pre_if,
                main: runs.main.ok_or(ManifestError::NoMain)?,
                post: runs.post,
                post_if: runs.post_if,
            }),
            "composite" => Runs::Composite(Composite {
                steps: runs
                    .steps
                    .into_iter()
                    .map(|step| Step::read(step, None, None))
                    .collect::<Result<_, _>>()?,
                outputs: raw
                    .outputs
                    .into_iter()
                    .filter_map(|(name, output)| Some((name, output.value?)))
                    .collect(),
            }),
            "docker" => container(runs)?,
            _ => return Err(ManifestError::Unsupported(runs.using)),
        };
        let inputs = raw
            .inputs
            .into_iter()
            .map(|(name, input)| (name, input.unwrap_or_default()))
            .collect();
        Ok(Self { inputs, runs })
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
        let node = Node {
            pre: None,
            pre_if: None,
            main: "dist/index.js".to_owned(),
            post: Some("dist/index.js".to_owned()),
            post_if: Some("success()".to_owned()),
        };
        assert_eq!(manifest.runs, Runs::Node(node));
    }

    #[test]
    fn reads_a_composite_action() {
        let manifest = Manifest::parse(
            r"
outputs:
  version: { description: x, value: '${{ steps.a.outputs.v }}' }
  unset: { description: y }
runs:
  using: composite
  steps:
    - { id: a, run: x, shell: sh }
    - uses: actions/checkout@v4
",
        )
        .unwrap();
        assert!(matches!(
            &manifest.runs,
            Runs::Composite(composite)
                if composite.steps.len() == 2 && composite.outputs.keys().eq(["version"])
        ));
    }

    #[test]
    fn reads_a_docker_action() {
        let manifest = Manifest::parse(
            r"
runs:
  using: docker
  image: docker://alpine:3
  entrypoint: /run.sh
  args: ['${{ inputs.who }}', two]
  env: { A: b }
  post-entrypoint: /clean.sh
",
        )
        .unwrap();
        let expected = Container {
            image: Source::Image(Image::parse("docker://alpine:3").unwrap()),
            entrypoint: Some("/run.sh".to_owned()),
            args: vec!["${{ inputs.who }}".to_owned(), "two".to_owned()],
            env: [("A".to_owned(), "b".to_owned())].into(),
            pre: None,
            pre_if: None,
            post: Some("/clean.sh".to_owned()),
            post_if: None,
        };
        assert_eq!(manifest.runs, Runs::Container(expected));
        for image in ["Dockerfile", "./Dockerfile"] {
            let text = format!("runs: {{ using: docker, image: {image} }}");
            let runs = Manifest::parse(&text).unwrap().runs;
            assert!(matches!(
                runs,
                Runs::Container(Container { image: Source::Dockerfile(path), .. })
                    if path == "Dockerfile"
            ));
        }
        for runs in [
            "using: docker",
            "using: docker, image: 'docker://'",
            "using: docker, image: ../Dockerfile",
            "using: docker, image: /Dockerfile",
        ] {
            let error = Manifest::parse(&format!("runs: {{ {runs} }}"));
            assert!(matches!(error, Err(ManifestError::NoImage)), "{runs}");
        }
    }

    #[test]
    fn refuses_other_actions() {
        assert!(matches!(
            Manifest::parse("runs: { using: go }"),
            Err(ManifestError::Unsupported(_))
        ));
        assert!(matches!(
            Manifest::parse("runs: { using: composite, steps: [{ uses: ../up }] }"),
            Err(ManifestError::Step(_))
        ));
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
