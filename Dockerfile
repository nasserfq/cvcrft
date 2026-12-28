# syntax=docker/dockerfile:1
# check=error=true

# This Dockerfile is designed for production, not development. Use with Kamal or build'n'run by hand:
# docker build -t trends .
# docker run -d -p 80:80 -e RAILS_MASTER_KEY=<value from config/master.key> --name trends trends

# For a containerized dev environment, see Dev Containers: https://guides.rubyonrails.org/getting_started_with_devcontainer.html

# Make sure RUBY_VERSION matches the Ruby version in .ruby-version
ARG RUBY_VERSION=3.3.14
# --build-arg SEERA_RUBY=none: the image without Ruby (stage final-none below, rust/README.md
# "Image without Ruby"). The default, ruby, is the image production runs.
ARG SEERA_RUBY=ruby
FROM docker.io/library/ruby:$RUBY_VERSION-slim AS base

# Rails app lives here
WORKDIR /rails

# Install base packages
RUN apt-get update -qq && \
    apt-get install --no-install-recommends -y curl libjemalloc2 libvips postgresql-client && \
    rm -rf /var/lib/apt/lists /var/cache/apt/archives

# Set production environment
ENV RAILS_ENV="production" \
    BUNDLE_DEPLOYMENT="1" \
    BUNDLE_PATH="/usr/local/bundle" \
    BUNDLE_WITHOUT="development"

# Throw-away build stage to reduce size of final image
FROM base AS build

# Install packages needed to build gems and Node.js
RUN apt-get update -qq && \
    apt-get install --no-install-recommends -y build-essential git libpq-dev libyaml-dev pkg-config curl python3 make g++ && \
    curl -fsSL https://deb.nodesource.com/setup_20.x | bash - && \
    apt-get install --no-install-recommends -y nodejs && \
    rm -rf /var/lib/apt/lists /var/cache/apt/archives

# Install application gems
COPY Gemfile Gemfile.lock ./
RUN bundle install && \
    rm -rf ~/.bundle/ "${BUNDLE_PATH}"/ruby/*/cache "${BUNDLE_PATH}"/ruby/*/bundler/gems/*/.git && \
    bundle exec bootsnap precompile --gemfile

# Copy application code
COPY . .

# Install exactly the JavaScript packages pinned in package-lock.json, so two
# builds of the same commit get the same packages (bun.lock and yarn.lock are
# not used here). @parcel/watcher is rebuilt from source for this platform.
RUN rm -rf node_modules && \
    npm ci --include=optional && \
    npm rebuild @parcel/watcher --build-from-source

# Use real npm for CSS building

# Remove problematic CSS files from manifest to avoid SassC processing
RUN sed -i '/link application.css/d' frontend/assets/config/manifest.js && \
    sed -i '/link_directory.*stylesheets/d' frontend/assets/config/manifest.js

# Precompile bootsnap code for faster boot times
RUN bundle exec bootsnap precompile app/ lib/ packs/

# Precompiling assets for production without requiring secret RAILS_MASTER_KEY.
# --build-arg SEERA_ASSETS=node builds the same files without Ruby (bin/build-assets;
# bin/compare-assets checks they are byte-equal).
ARG SEERA_ASSETS=rails
RUN if [ "$SEERA_ASSETS" = node ]; then \
      node bin/build-assets; \
    else \
      SECRET_KEY_BASE_DUMMY=1 ./bin/rails assets:precompile; \
    fi

# Build CSS and copy to public directory for direct access
RUN npm run build:css && mkdir -p public/assets && cp frontend/assets/builds/application.css public/assets/application.css


# Rust front door (rust/app): one binary that takes port 80 and starts Rails
# behind it (bin/docker-entrypoint, bin/rails-behind-front-door). Same Debian
# release as the Ruby image, so it links against the same glibc.
FROM docker.io/library/rust:1.97-slim-trixie AS front-door

# The front door starts Rails from here (its repository root, read at build time).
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


# Final stage for app image
FROM base AS final-ruby

# Seera Apply browser submitters (packs/job_applications): headless Chromium driven by Ferrum.
RUN apt-get update -qq && \
    apt-get install --no-install-recommends -y chromium fonts-liberation fonts-dejavu-core && \
    rm -rf /var/lib/apt/lists /var/cache/apt/archives

# Copy built artifacts: gems, application
COPY --from=build "${BUNDLE_PATH}" "${BUNDLE_PATH}"
COPY --from=build /rails /rails
COPY --from=front-door /rails/rust/app/target/release/seera /rails/bin/seera-front-door

# Run and own only the runtime files as a non-root user for security
RUN groupadd --system --gid 1000 rails && \
    useradd rails --uid 1000 --gid 1000 --create-home --shell /bin/bash && \
    chown -R rails:rails db log storage tmp
USER 1000:1000

# Entrypoint prepares the database.
ENTRYPOINT ["/rails/bin/docker-entrypoint"]

# Start server via Thruster by default, this can be overwritten at runtime.
# The entrypoint puts the Rust front door in front of it unless SEERA_FRONT_DOOR=off.
EXPOSE 80
CMD ["./bin/thrust", "./bin/rails", "server"]


# What the image without Ruby holds, gathered from the build stage: the data files the front door
# and the worker read at runtime under /rails (config/ YAML, locales, icons and credentials,
# db/rust_migrate, public/ with the built assets, vendor/fonts), the Chromium wrapper, and
# Thruster's Go binary from its platform gem (it needs no Ruby). No app/, packs/, lib/ or
# Gemfile.lock: what Rust took from the Ruby files is compiled in (rust/app/src/ported.json).
FROM build AS no-ruby-files
RUN mkdir -p /out/bin /out/log /out/storage /out/tmp/pids && \
    cp -a config db public vendor /out/ && \
    rm -rf /out/vendor/bundle && \
    cp -a bin/chromium-clean /out/bin/ && \
    thrust=$(find "${BUNDLE_PATH}" -type f -name thrust -path '*/thruster-*/exe/*-linux*/thrust' | head -n 1) && \
    [ -n "$thrust" ] && cp "$thrust" /out/bin/thrust && \
    cp bin/docker-entrypoint-no-ruby /out/bin/


# Image without Ruby (--build-arg SEERA_RUBY=none): no ruby, bundle or node. The front door serves
# every route with no Rails behind it (SEERA_ORIGINAL=none), `seera migrate` prepares the databases
# and `seera worker` runs the jobs and cron. Same Debian release as the front door's build image.
FROM docker.io/library/debian:trixie-slim AS final-none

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

COPY --from=no-ruby-files /out /rails
COPY --from=front-door /rails/rust/app/target/release/seera /rails/bin/seera-front-door

RUN groupadd --system --gid 1000 rails && \
    useradd rails --uid 1000 --gid 1000 --create-home --shell /bin/bash && \
    chown -R rails:rails db log storage tmp
USER 1000:1000

# The same role commands as the Ruby image (config/deploy.yml): the default web command and the
# worker role's `bundle exec sidekiq ...` are mapped to the front door and `seera worker`.
ENTRYPOINT ["/rails/bin/docker-entrypoint-no-ruby"]
EXPOSE 80
CMD ["./bin/thrust", "./bin/rails", "server"]


# The image built: final-ruby unless --build-arg SEERA_RUBY=none.
FROM final-${SEERA_RUBY}
