# frozen_string_literal: true

# A local Moyasar over HTTPS, for rust/fixtures/moyasar-tls-cross-check: a TLS server on 127.0.0.1
# with CERT (for `localhost`, signed by the check's own CA) that appends every request it reads to
# OUT as one JSON line (`head`: the request line and headers as sent, `body`), then answers:
#
#   POST /v1/invoices         amount 1900: 200, a new invoice `inv_tls_<n>` with its checkout URL;
#                             any other amount: 503 {"message":"Service unavailable"}
#   GET  /v1/invoices/<id>    200, the invoice paid (1900 SAR)
#
# With MODE_FILE (rust/fixtures/moyasar-sentry-cross-check, moyasar-callback-cross-check), what it
# holds when a request arrives overrides that: `drop` closes the connection without an answer
# (Net::HTTP raises EOFError), `garbage` answers 200 with a body that is not JSON
# (MoyasarClient::Error, rescued), `list` answers 500 with a JSON list (`data['message']` raises
# TypeError), `down` answers 503 {"message":"Service unavailable"}, `invoice {...}` answers a fetch
# with the paid invoice merged with that JSON (another status, amount, currency or id); anything
# else, as above.
#
# Plain Ruby and its openssl, no gems.
#
#   ruby rust/fixtures/moyasar_tls_sink.rb PORT_FILE OUT CERT KEY [MODE_FILE]
require "socket"
require "openssl"
require "json"

port_file, out, cert, key, mode_file = ARGV
abort "usage: ruby rust/fixtures/moyasar_tls_sink.rb PORT_FILE OUT CERT KEY [MODE_FILE]" unless port_file && out && cert && key

context = OpenSSL::SSL::SSLContext.new
context.cert = OpenSSL::X509::Certificate.new(File.read(cert))
context.key = OpenSSL::PKey.read(File.read(key))
tcp = TCPServer.new("127.0.0.1", 0)
server = OpenSSL::SSL::SSLServer.new(tcp, context)
File.write(port_file, tcp.addr[1].to_s)
invoices = 0
lock = Mutex.new

def answer(status, data)
  body = JSON.generate(data)
  "HTTP/1.1 #{status}\r\nContent-Type: application/json\r\nContent-Length: #{body.bytesize}\r\n\r\n#{body}"
end

loop do
  client = begin
    server.accept
  rescue OpenSSL::SSL::SSLError => e
    warn "moyasar tls sink: #{e.message}"
    next
  end
  Thread.new(client) do |socket|
    head = String.new(encoding: Encoding::UTF_8)
    while (line = socket.gets("\r\n")) && line != "\r\n"
      head << line
    end
    length = head[/^content-length: *(\d+)/i, 1].to_i
    body = (length.positive? ? socket.read(length).to_s : +"").force_encoding(Encoding::UTF_8)
    lock.synchronize do
      File.open(out, "a") { |f| f.write("#{JSON.generate({ head: head, body: body })}\n") }
    end
    method, path = head.split(" ", 3)
    mode = mode_file && File.exist?(mode_file) ? File.read(mode_file).strip : ""
    next if mode == "drop"

    reply =
      if mode == "garbage"
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 9\r\n\r\n<html>oh!"
      elsif mode == "list"
        answer("500 Internal Server Error", [ "down" ])
      elsif mode == "down"
        answer("503 Service Unavailable", { type: "api_error", message: "Service unavailable" })
      elsif method == "POST" && path == "/v1/invoices"
        if JSON.parse(body)["amount"] == 1900
          id = lock.synchronize { "inv_tls_#{invoices += 1}" }
          answer("200 OK", { id: id, status: "initiated", amount: 1900, currency: "SAR",
                             url: "https://checkout.moyasar.com/invoices/#{id}" })
        else
          answer("503 Service Unavailable", { type: "api_error", message: "Service unavailable" })
        end
      elsif method == "GET" && (id = path[%r{\A/v1/invoices/([^/?]+)\z}, 1])
        invoice = { "id" => id, "status" => "paid", "amount" => 1900, "currency" => "SAR" }
        invoice.merge!(JSON.parse(mode.delete_prefix("invoice "))) if mode.start_with?("invoice ")
        answer("200 OK", invoice)
      else
        answer("404 Not Found", { message: "Not found" })
      end
    socket.write(reply)
  rescue StandardError => e
    warn "moyasar tls sink: #{e.class}: #{e.message}"
  ensure
    socket.close rescue nil
  end
end
