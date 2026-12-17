# frozen_string_literal: true

# The cases whose PDF Rust draws (seed_pdf.rb --drawn), sent to a front door with the PDF units
# switched off (Rails answers) and to one with them on: the same status, headers (but ETag and
# Content-Length, which follow the PDF's bytes), cookies and session (decrypted, flash included).
# Writes each PDF body to OUT/rails/<case>.pdf and OUT/rust/<case>.pdf for compare.rb, which checks
# their pages, text runs and positions. The rate limit is cleared before every request.
#
#   ruby rust/fixtures/pdf_render/http_check.rb CASES.jsonl RAILS_URL RUST_URL OUT CACHE_DATABASE_URL
#
# Plain Ruby: the session is decrypted with rust/rails-server's dummy SECRET_KEY_BASE. Exits 1 on
# any difference.
require "json"
require "net/http"
require "openssl"
require "base64"
require "cgi"
require "fileutils"

cases_path, rails_url, rust_url, out, cache_url = ARGV
abort "usage: http_check.rb CASES.jsonl RAILS_URL RUST_URL OUT CACHE_DATABASE_URL" unless cache_url

KEY = OpenSSL::PKCS5.pbkdf2_hmac("rust-record-not-a-secret", "authenticated encrypted cookie", 1000, 32,
                                 OpenSSL::Digest.new("SHA1"))
# What changes with every answer, or with the PDF's bytes (rust/README.md, CV PDFs).
VOLATILE = %w[date x-request-id x-runtime etag content-length set-cookie].freeze

def session(raw)
  data, iv, tag = CGI.unescape(raw).split("--").map { |part| Base64.strict_decode64(part) }
  cipher = OpenSSL::Cipher.new("aes-256-gcm").decrypt
  cipher.key = KEY
  cipher.iv = iv
  cipher.auth_tag = tag
  cipher.auth_data = ""
  message = JSON.parse(cipher.update(data) + cipher.final).dig("_rails", "message")
  JSON.parse(Base64.strict_decode64(message))
end

# Each cookie by name: the session decrypted, the others without their expiry time.
def cookies(response)
  (response.get_fields("set-cookie") || []).to_h do |line|
    name, value = line.split(";", 2).first.split("=", 2)
    if name == "_cvcraft_session"
      [ name, [ session(value), line.split(";", 2).last.sub(/expires=[^;]*/, "") ] ]
    else
      [ name, line.sub(/expires=[^;]*/, "") ]
    end
  end
end

def request(base, kase)
  uri = URI.join(base, kase["path"])
  klass = kase["method"] == "HEAD" ? Net::HTTP::Head : Net::HTTP::Get
  req = klass.new(uri)
  (kase["headers"] || {}).each { |name, value| req[name] = value }
  req["X-Forwarded-Proto"] = "https"
  Net::HTTP.start(uri.host, uri.port, read_timeout: 60) { |http| http.request(req) }
end

def clear_rate_limits(cache_url)
  sql = "DELETE FROM solid_cache_entries WHERE convert_from(key, 'UTF8') LIKE '%rate-limit:resumes:pdf:%' " \
        "OR convert_from(key, 'UTF8') LIKE '%rate-limit:api/translations:pdf:%'"
  system("psql", cache_url, "-X", "-q", "-c", sql, exception: true)
end

def shape(response)
  headers = response.each_header.to_h.except(*VOLATILE)
  headers["location"] = headers["location"].sub(%r{\Ahttps?://[^/]+}, "BASE") if headers["location"]
  { status: response.code, headers: headers, cookies: cookies(response) }
end

FileUtils.mkdir_p([ File.join(out, "rails"), File.join(out, "rust") ])
failures = []
pdfs = 0
cases = File.readlines(cases_path, encoding: "UTF-8").map { |line| JSON.parse(line) }
cases.each do |kase|
  answers = { "rails" => rails_url, "rust" => rust_url }.to_h do |side, base|
    clear_rate_limits(cache_url)
    response = request(base, kase)
    [ side, [ response, shape(response) ] ]
  end
  (rails, theirs), (rust, ours) = answers.values_at("rails", "rust")
  failures << "#{kase["name"]}: rails #{theirs.inspect}\n  rust #{ours.inspect}" if theirs != ours
  next unless rails["content-type"] == "application/pdf" && kase["method"] != "HEAD"

  pdfs += 1
  File.binwrite(File.join(out, "rails", "#{kase["name"]}.pdf"), rails.body)
  File.binwrite(File.join(out, "rust", "#{kase["name"]}.pdf"), rust.body)
end

puts "#{cases.size} requests: #{cases.size - failures.size} with the same status, headers and session; #{pdfs} PDFs to compare"
failures.each { |failure| puts "DIFFERENT #{failure}" }
exit(failures.empty? ? 0 : 1)
