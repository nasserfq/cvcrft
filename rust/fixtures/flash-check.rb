# frozen_string_literal: true

# The recording normalizes the session cookie, so replay does not see the flash a write leaves in
# it. This runs the write cases (rust/inputs/resumes.jsonl, `write-*`, in the recording's order)
# against Rails, then against the front door, each on a freshly seeded database, and compares
# every answer's status and the flash its session cookie carries.
#
#   DATABASE_URL=postgres://postgres:postgres@localhost:5432 ruby rust/fixtures/flash-check.rb [PREFIX]
#
# Needs the release build (rust/front-door). Plain Ruby: the cookie is decrypted with
# rust/rails-server's dummy SECRET_KEY_BASE. Exits 1 on any difference.
require "json"
require "net/http"
require "openssl"
require "base64"
require "socket"
require "cgi"

ROOT = File.expand_path("../..", __dir__)
PREFIX = ARGV.fetch(0, "write-")
# rust/rails-server's dummy key; the app derives its cookie keys with SHA1 (rails_session::KeyDigest::APP).
KEY = OpenSSL::PKCS5.pbkdf2_hmac("rust-record-not-a-secret", "authenticated encrypted cookie", 1000, 32, OpenSSL::Digest.new("SHA1"))

def session(raw)
  data, iv, tag = CGI.unescape(raw).split("--").map { |part| Base64.strict_decode64(part) }
  cipher = OpenSSL::Cipher.new("aes-256-gcm").decrypt
  cipher.key = KEY
  cipher.iv = iv
  cipher.auth_tag = tag
  cipher.auth_data = ""
  envelope = JSON.parse(cipher.update(data) + cipher.final).fetch("_rails")
  envelope.key?("data") ? envelope["data"] : JSON.parse(Base64.strict_decode64(envelope.fetch("message")))
end

def free_port
  server = TCPServer.new("127.0.0.1", 0)
  server.addr[1].tap { server.close }
end

def run(command)
  system("rust/fixtures/db-reset.sh", out: File::NULL, err: File::NULL, chdir: ROOT) or abort "db-reset failed"
  port = free_port
  pid = Process.spawn(command, port.to_s, chdir: ROOT, out: File::NULL, err: File::NULL, pgroup: true)
  begin
    240.times do
      break if Net::HTTP.get_response("127.0.0.1", "/up", port).code == "200"
    rescue SystemCallError, Net::ReadTimeout
      sleep 0.5
    end
    cases = File.readlines(File.join(ROOT, "rust/inputs/resumes.jsonl"), encoding: "UTF-8").map { |line| JSON.parse(line) }
    cases.select { |c| c["name"].start_with?(PREFIX) }.sort_by { |c| c["name"] }.map do |c|
      http = Net::HTTP.new("127.0.0.1", port)
      request = Net::HTTPGenericRequest.new(c["method"], !c["body"].nil?, c["method"] != "HEAD", c["path"], c.fetch("headers", {}))
      request.body = c["body"] if c["body"]
      response = http.request(request)
      cookie = Array(response.get_fields("set-cookie")).find { |line| line.start_with?("_cvcraft_session=") }
      flash = cookie && session(cookie[/\A_cvcraft_session=([^;]*)/, 1])["flash"]
      [ c["name"], response.code, flash && flash["flashes"] ]
    end
  ensure
    Process.kill("TERM", -pid)
    Process.wait(pid)
  end
end

rails = run("rust/rails-server")
rust = run("rust/front-door")
differences = rails.zip(rust).reject { |a, b| a == b }
differences.each { |a, b| warn "DIFF #{a[0]}: Rails #{a[1]} #{a[2].inspect}, Rust #{b[1]} #{b[2].inspect}" }
abort "#{differences.size} of #{rails.size} write cases differ" if differences.any?
puts "#{rails.size} write cases: the same status and flash from Rails and Rust"
