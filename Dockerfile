# Rustclad server: the REST API over one Rustclad database file.
# The workspace points at the repositories next to it, so those come in as named build contexts:
#
#   docker build --build-context extras=../Libs --build-context nrl=../Nrl -t rustclad .
#   docker run -p 3000:3000 -e RUSTCLAD_KEY=choose-a-key -v rustclad-data:/data rustclad
#
# Without RUSTCLAD_KEY the container makes one up and prints it in its log.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY --from=extras . /src/Libs
COPY --from=nrl . /src/Nrl
COPY . /src/Rustclad
WORKDIR /src/Rustclad
RUN cargo build --release -p rustclad-cli

FROM debian:bookworm-slim
RUN useradd --system --home-dir /data --shell /usr/sbin/nologin rustclad \
    && mkdir -p /data \
    && chown rustclad /data
COPY --from=build /src/Rustclad/target/release/rustclad-cli /usr/local/bin/rustclad-cli
USER rustclad
VOLUME /data
EXPOSE 3000
ENTRYPOINT ["/usr/local/bin/rustclad-cli", "serve", "/data/app.rcl", "0.0.0.0:3000"]
