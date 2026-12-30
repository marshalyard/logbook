FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
# The git tag is the version (ADR 8); Cargo.toml and Cargo.lock hold a placeholder.
ARG VERSION=0.0.0
RUN sed -i "s/^version = \".*\"/version = \"$VERSION\"/" Cargo.toml \
    && sed -i "/^name = \"logbook\"\$/{n;s/.*/version = \"$VERSION\"/}" Cargo.lock \
    && cargo build --release --locked && mkdir /data

# No shell or package manager: only glibc, certificates, time zones and a user.
FROM gcr.io/distroless/cc-debian12:nonroot
LABEL org.opencontainers.image.source="https://github.com/marshalyard/logbook" \
      org.opencontainers.image.description="The logs of functions and components, kept in a store of its own" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"
COPY LICENSE-MIT LICENSE-APACHE /usr/share/doc/logbook/
COPY --from=build /src/target/release/logbook /usr/local/bin/logbook
# A volume mounted here takes this owner, so that it can be written to.
COPY --from=build --chown=65532:65532 /data /var/lib/logbook
USER 65532:65532
EXPOSE 8030
ENTRYPOINT ["/usr/local/bin/logbook"]
CMD ["run", "/etc/logbook/config.yaml"]
