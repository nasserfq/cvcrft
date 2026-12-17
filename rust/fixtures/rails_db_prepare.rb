# `bin/rails db:prepare`, with the queue database named by QUEUE_DATABASE_NAME
# (config/database.yml names it outright, so two checkouts would share it): the
# reference the `seera migrate` tests compare against
# (rust/app/src/migrate/tests.rs) and bin/seera-baseline dumps into
# db/rust_migrate/baseline/. Run with `bin/rails runner` in production.
require "rake"

config = Rails.application.config.database_configuration.deep_dup
config.fetch(Rails.env).fetch("queue")["database"] = ENV.fetch("QUEUE_DATABASE_NAME")
ActiveRecord::Base.configurations = config

Rails.application.load_tasks
Rake::Task["db:prepare"].invoke
