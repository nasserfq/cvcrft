# syntax=docker/dockerfile:1
# check=error=true

# The production image (rust/README.md "The image"): the Rust front door (rust/app, binary seera)
# behind Thruster, `seera migrate` and `seera worker`. No Ruby, Bundler or Node in it. Build with
# Kamal (config/deploy.yml) or by hand:
#   docker build -t seera .
#   docker run -d -p 80:80 -e RAILS_MASTER_KEY=<value from config/master.key> --name seera seera

# config/deploy.yml's builder.args still pass these (none, node), from when the image could hold
# Ruby; they change nothing. Any other value is refused.
ARG SEERA_RUBY=none
ARG SEERA_ASSETS=node


# The assets: Tailwind, Propshaft's digested files and Vite's build in public/ (bin/build-assets).
FROM docker.io/library/node:20-bookworm-slim AS assets

ARG SEERA_RUBY
ARG SEERA_ASSETS
RUN if [ "$SEERA_RUBY" != none ] || [ "$SEERA_ASSETS" != node ]; then \
      echo "SEERA_RUBY=$SEERA_RUBY SEERA_ASSETS=$SEERA_ASSETS: the image has no Ruby; use none and node" >&2; \
      exit 1; \
    fi

# python3, make and g++ rebuild @parcel/watcher from source.
RUN apt-get update -qq && \
    apt-get install --no-install-recommends -y python3 make g++ && \
    rm -rf /var/lib/apt/lists /var/cache/apt/archives

WORKDIR /rails

# Install exactly the JavaScript packages pinned in package-lock.json, so two
# builds of the same commit get the same packages (bun.lock and yarn.lock are
# not used here). @parcel/watcher is rebuilt from source for this platform.
COPY package.json package-lock.json ./
RUN npm ci --include=optional && \
    npm rebuild @parcel/watcher --build-from-source

COPY . .

# Propshaft's manifest.js loses its application.css and stylesheets links, as in every production
# build so far (public/assets/.manifest.json's digests depend on it).
RUN sed -i '/link application.css/d' frontend/assets/config/manifest.js && \
    sed -i '/link_directory.*stylesheets/d' frontend/assets/config/manifest.js

# The built CSS is also served undigested, at /assets/application.css.
RUN node bin/build-assets && \
    mkdir -p public/assets && cp frontend/assets/builds/application.css public/assets/application.css

# What the image holds under /rails besides the binaries: the data files the front door and the
# worker read at runtime (config/ YAML, locales, icons and credentials, db/rust_migrate, public/
# with the built assets, vendor/fonts), the Chromium wrapper and the entrypoint. What Rust took
# from the Ruby files is compiled in (rust/app/src/ported.json).
RUN mkdir -p /out/bin /out/log /out/storage /out/tmp/pids && \
    cp -a config db public vendor /out/ && \
    cp -a bin/chromium-clean bin/docker-entrypoint /out/bin/


# Thruster (bin/thrust) from its GitHub tag, checked against the gem's binary (bin/build-thruster).
# Pure Go, so it is built on the build machine for the target platform.
FROM --platform=$BUILDPLATFORM docker.io/library/golang:1.25.5-trixie AS thruster
ARG TARGETARCH
COPY bin/build-thruster /usr/local/bin/build-thruster
RUN build-thruster /out/thrust "${TARGETARCH:-amd64}"


# Rust front door (rust/app). Same Debian release as the final image, so it links against the
# same glibc.
FROM docker.io/library/rust:1.97-slim-trixie AS front-door

# The repository root, read at build time.
ENV RUST_ANYTHING_REPO=/rails
WORKDIR /rails/rust/app

# Dependencies first, in a layer of their own: a change to src/ rebuilds only the front door.
COPY rust/app/Cargo.toml rust/app/Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && \
    cargo build --release --locked && \
    rm -rf src

COPY rust/app/src ./src
RUN touch src/main.rs && \
    cargo build --release --locked && \
    strip target/release/seera


# The image: the front door serves every route with no Rails behind it (SEERA_ORIGINAL=none),
# `seera migrate` prepares the databases and `seera worker` runs the jobs and cron.
FROM docker.io/library/debian:trixie-slim AS final

WORKDIR /rails

# CA roots for rustls-native-certs; Chromium and fonts for Seera Apply's browser channel and the PDFs.
RUN apt-get update -qq && \
    apt-get install --no-install-recommends -y ca-certificates curl chromium fonts-liberation fonts-dejavu-core && \
    rm -rf /var/lib/apt/lists /var/cache/apt/archives

ENV RAILS_ENV="production" \
    SEERA_ORIGINAL="none" \
    SEERA_MIGRATE="rust" \
    SEERA_RUST_WORKER="on" \
    SEERA_RUST_CRON="on"

COPY --from=assets /out /rails
COPY --from=thruster /out/thrust /rails/bin/thrust
COPY --from=front-door /rails/rust/app/target/release/seera /rails/bin/seera-front-door

RUN groupadd --system --gid 1000 rails && \
    useradd rails --uid 1000 --gid 1000 --create-home --shell /bin/bash && \
    chown -R rails:rails db log storage tmp
USER 1000:1000

# config/deploy.yml's role commands, unchanged: the default web command and the worker role's
# `bundle exec sidekiq ...` run the front door and `seera worker` (bin/docker-entrypoint).
ENTRYPOINT ["/rails/bin/docker-entrypoint"]
EXPOSE 80
CMD ["./bin/thrust", "./bin/rails", "server"]
