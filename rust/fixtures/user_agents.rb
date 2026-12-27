# frozen_string_literal: true

# Writes rust/fixtures/user_agents.json: what this app's Rails does with each User-Agent in
# rust/fixtures/user_agents.txt, for the tests in rust/app/src/allow_browser.rs. Each one is a
# real GET /privacy through the whole middleware stack, so the verdict is ApplicationController's
# allow_browser as it runs (actionpack's BrowserBlocker and the useragent gem):
#
#   allowed  the page (200)
#   blocked  public/406-unsupported-browser.html (406)
#   error    anything else (the useragent gem can raise on a few odd agents)
#
# Run through rust/fixtures/write-session-fixtures (production environment, like the recording):
#
#   rust/rails-server --runner rust/fixtures/user_agents.rb rust/fixtures/user_agents.json
require "json"

out = ARGV.fetch(0) { abort "usage: user_agents.rb OUT.json" }
corpus = File.join(__dir__, "user_agents.txt")

agents = File.readlines(corpus, chomp: true).filter_map do |line|
  next if line.empty? || line.start_with?("#")

  case line
  when "(empty)" then ""
  when "(blank)" then " \t "
  else line
  end
end

verdicts = agents.map do |agent|
  env = Rack::MockRequest.env_for("https://example.test/privacy", "HTTP_USER_AGENT" => agent.b)
  status, _headers, body = Rails.application.call(env)
  body.close if body.respond_to?(:close)
  verdict = { 200 => "allowed", 406 => "blocked" }.fetch(status, "error")
  { "user_agent" => agent, "rails" => verdict }
end

fixtures = {
  "gems" => %w[actionpack useragent].to_h { |name| [ name, Gem.loaded_specs.fetch(name).version.to_s ] },
  "supported_browsers" => ApplicationController::SUPPORTED_BROWSERS.transform_keys(&:to_s)
                                                                   .transform_values { |v| v && v.to_s },
  "link_preview_crawler" => ApplicationController::LINK_PREVIEW_CRAWLER.to_s,
  "verdicts" => verdicts
}
File.write(out, JSON.pretty_generate(fixtures) + "\n")
counts = verdicts.map { |v| v["rails"] }.tally.sort.map { |verdict, n| "#{n} #{verdict}" }.join(", ")
puts "#{out}: #{verdicts.size} user agents (#{counts})"
