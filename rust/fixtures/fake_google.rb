# frozen_string_literal: true

# A local stand-in for Google's OAuth endpoints, for rust/fixtures/google-cross-check: plain HTTP on
# 127.0.0.1, every request appended to OUT as one JSON line (`head`: the request line and headers,
# `body`). Rails (OmniAuth, through GOOGLE_OAUTH_URL, packs/accounts/lib/social_auth.rb) and the Rust
# front door (the same variable) both talk to it. Plain Ruby, no gems.
#
#   POST /token                 the authorization code's grant. The code names a profile:
#                               `code-<profile>`; `code-refused` answers 400 invalid_grant.
#   POST /oauth2/v3/tokeninfo   the access token's scope (`tokeninfo-fails` profile: 500).
#   GET  /oauth2/v3/userinfo    the profile of the Bearer token (`userinfo-fails` profile: 500).
#
# Profiles (`<side>-<name>`, `<side>` `rust` or `rails`, the email `<side>-<name>@google.rust.test`
# unless said):
#   new, linked, by-email, unconsented, no-consent-new: a verified email
#   unverified:      email_verified false
#   no-email:        no email
#   short-name:      name "A", given and family names absent: the email's name is used
#   expired:         an ID token that expired two hours ago (Rails raises: 500)
#
#   ruby rust/fixtures/fake_google.rb PORT_FILE OUT CLIENT_ID
require "socket"
require "json"
require "base64"
require "uri"

port_file, out, client_id = ARGV
abort "usage: ruby rust/fixtures/fake_google.rb PORT_FILE OUT CLIENT_ID" unless port_file && out && client_id

server = TCPServer.new("127.0.0.1", 0)
File.write(port_file, server.addr[1].to_s)
lock = Mutex.new

def answer(status, data)
  body = JSON.generate(data)
  "HTTP/1.1 #{status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: #{body.bytesize}\r\n" \
    "Connection: close\r\n\r\n#{body}"
end

def b64(data) = Base64.urlsafe_encode64(JSON.generate(data), padding: false)

def profile(who)
  email = "#{who}@google.rust.test"
  base = { "sub" => "g-#{who}", "name" => "Google #{who}", "given_name" => "Google", "family_name" => who,
           "picture" => "https://lh3.googleusercontent.test/a/#{who}=s96-c", "email" => email, "email_verified" => true }
  case who.sub(/\A(rust|rails)-/, "")
  when "unverified" then base.merge("email_verified" => false)
  when "no-email" then base.except("email", "email_verified")
  when "short-name" then base.merge("name" => "A").except("given_name", "family_name")
  else base
  end
end

loop do
  Thread.new(server.accept) do |socket|
    head = String.new(encoding: Encoding::UTF_8)
    while (line = socket.gets("\r\n")) && line != "\r\n"
      head << line
    end
    length = head[/^content-length: *(\d+)/i, 1].to_i
    body = (length.positive? ? socket.read(length).to_s : +"").force_encoding(Encoding::UTF_8)
    lock.synchronize { File.open(out, "a") { |f| f.write("#{JSON.generate({ head: head, body: body })}\n") } }
    method, path = head.split(" ", 3)
    form = URI.decode_www_form(body).to_h
    bearer = head[/^authorization: *Bearer (\S+)/i, 1].to_s
    name = ->(token) { token.delete_prefix("at-") }
    reply =
      if method == "POST" && path == "/token"
        who = form["code"].to_s.delete_prefix("code-")
        if who.end_with?("-refused") || form["grant_type"] != "authorization_code"
          answer("400 Bad Request", { error: "invalid_grant", error_description: "Bad Request" })
        else
          now = Time.now.to_i
          exp = who.end_with?("-expired") ? now - 7200 : now + 3600
          claims = { iss: "https://accounts.google.com", azp: client_id, aud: client_id, sub: "g-#{who}",
                     email: "#{who}@google.rust.test", email_verified: true, iat: exp - 3600, exp: exp }
          id_token = "#{b64({ alg: 'RS256', kid: 'fake', typ: 'JWT' })}.#{b64(claims)}.c2lnbmF0dXJl"
          answer("200 OK", { access_token: "at-#{who}", expires_in: 3599, token_type: "Bearer",
                             scope: "openid https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile",
                             id_token: id_token })
        end
      elsif method == "POST" && path == "/oauth2/v3/tokeninfo"
        who = name.(form["access_token"].to_s)
        if who.end_with?("-tokeninfo-fails")
          answer("500 Internal Server Error", { error: "internal_failure" })
        else
          answer("200 OK", { aud: client_id, scope: "openid email profile", expires_in: "3500", sub: "g-#{who}" })
        end
      elsif method == "GET" && path == "/oauth2/v3/userinfo"
        who = name.(bearer)
        if who.end_with?("-userinfo-fails")
          answer("500 Internal Server Error", { error: { code: 500, message: "Internal error" } })
        else
          answer("200 OK", profile(who))
        end
      else
        answer("404 Not Found", { error: "not_found" })
      end
    socket.write(reply)
  rescue StandardError => e
    warn "fake google: #{e.class}: #{e.message}"
  ensure
    socket.close rescue nil
  end
end
