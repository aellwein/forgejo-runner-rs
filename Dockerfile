# The image of a release. It holds the static binary that the release workflow built, so there is
# nothing to compile here. The build context is the directory with the binary.
#
# Distroless static has CA certificates and a non-root user, but no shell and no `node`, so this image
# runs jobs in containers only. To run host jobs, copy the binary into an image that has both.
# Pinned by digest so updates are proposed by Renovate.
FROM gcr.io/distroless/static-debian13:nonroot@sha256:8ce6dd87e9823c5b48dcfb2c8604714ccb351ce59607327bcc4957448da279b5
LABEL org.opencontainers.image.source="https://github.com/aellwein/forgejo-runner-rs"
LABEL org.opencontainers.image.description="Forgejo Actions runner written in Rust"
LABEL org.opencontainers.image.licenses="GPL-3.0-or-later"
COPY --chmod=0755 forgejo-runner /bin/forgejo-runner
# The licence travels with the binary.
COPY LICENSE NOTICE /usr/share/doc/forgejo-runner/
# Numeric, so Kubernetes can check runAsNonRoot. 65532 is the nonroot user of distroless.
USER 65532:65532
ENTRYPOINT ["/bin/forgejo-runner"]
