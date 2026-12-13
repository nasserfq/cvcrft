# frozen_string_literal: true

# A local stand-in for Sentry's ingest, for rust/fixtures/otp-cross-check's Sentry pass: answers
# every request `200 {}` and appends each envelope it gets (gunzipped) to OUT, one request after
# another. Plain Ruby, no gems.
#
#   ruby rust/fixtures/sentry_sink.rb PORT_FILE OUT
#
# Listens on a free port of 127.0.0.1 and writes it to PORT_FILE once ready.
require "socket"
require "zlib"
require "stringio"

port_file, out = ARGV
abort "usage: ruby rust/fixtures/sentry_sink.rb PORT_FILE OUT" unless port_file && out

server = TCPServer.new("127.0.0.1", 0)
File.write(port_file, server.addr[1].to_s)
loop do
  Thread.new(server.accept) do |client|
    request_line = client.gets("\r\n").to_s
    headers = {}
    while (line = client.gets("\r\n")) && line != "\r\n"
      name, value = line.chomp("\r\n").split(":", 2)
      headers[name.downcase] = value.to_s.strip
    end
    body = client.read(headers["content-length"].to_i).to_s
    body = Zlib::GzipReader.new(StringIO.new(body)).read if headers["content-encoding"] == "gzip"
    File.open(out, "a") { |f| f.flock(File::LOCK_EX); f.write("#{request_line.chomp("\r\n")}\n#{body}\n") }
    client.write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
  rescue StandardError => e
    warn "sentry sink: #{e.class}: #{e.message}"
  ensure
    client.close
  end
end
