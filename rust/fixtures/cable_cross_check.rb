# frozen_string_literal: true

# /cable in Rails and in Rust, frame by frame (rust/README.md, Action Cable): two front doors are
# running, Rails answering /cable behind RAILS_CABLE_URL and Rust behind RUST_CABLE_URL (its
# fallback journal at RUST_CABLE_JOURNAL); rust/fixtures/cable-cross-check starts both. This
# script, run by `rust/rails-server --runner`, plays the same sessions against each and compares
# what comes back:
#
#   - the handshake: the 101 and its WebSocket headers, the protocol picked from what the client
#     offers; another origin and a plain GET (Rust leaves both to Rails: they must be journaled);
#   - signed out, and a session whose password changed: `disconnect` unauthorized, then a close;
#   - signed in: `welcome`, then one command at a time and every frame it brings: subscribing to
#     the user's chat (as an integer, numeric strings, `::` in front), another user's, none, ids
#     Active Record casts to nothing or raises on, other channels, broken identifiers and
#     commands, unsubscribing; then broadcasts written by Rails (ActionCable.server.broadcast,
#     Solid Cable) to each chat, and a client close.
#
# Pings are taken out of the comparison (Rails pings on a server-wide timer) but each side must
# send one, with the time, within 3.5 seconds. Frames a step brings are compared as a set: Rails
# runs each subscription's callback on its own worker thread. Everything it writes is under
# @cross.cable.rust.test, removed first and last.
require "socket"

module CableCrossCheck
  DOMAIN = "cross.cable.rust.test"

  module_function

  def run
    @rails = URI(ENV.fetch("RAILS_CABLE_URL"))
    @rust = URI(ENV.fetch("RUST_CABLE_URL"))
    @journal = ENV.fetch("RUST_CABLE_JOURNAL")
    clean!
    @a = user("a")
    @b = user("b")
    @stale = user("stale")
    @chat = Coach::Chat.create!(user: @a, path: "scratch")
    @other = Coach::Chat.create!(user: @a, path: "scratch")
    @theirs = Coach::Chat.create!(user: @b, path: "scratch")
    @cookies = { a: cookie(@a), stale: cookie(@stale) }
    @stale.update!(password: SecureRandom.hex(16))

    since = mark
    rails = transcript(@rails)
    rust = transcript(@rust)
    rails.zip(rust).each do |(label, from_rails), (_, from_rust)|
      check from_rails == from_rust, "#{label}:\n  Rails #{from_rails.inspect}\n  Rust  #{from_rust.inspect}"
    end
    check rails.size == rust.size, "the transcripts differ in length"
    journaled = File.exist?(@journal) ? File.read(@journal).byteslice(since..).to_s.lines.map { |l| JSON.parse(l)["path"] } : []
    cable = journaled.count { |path| path.start_with?("/cable") }
    check cable == 2, "Rust left #{cable} /cable requests to Rails, not the 2 it should (another origin, a plain GET)"
    puts "cable cross-check: ok (#{rails.size} steps)"
  ensure
    clean!
  end

  def users = User.where("email LIKE ?", "%@#{DOMAIN}")

  def clean!
    ids = users.pluck(:id)
    Coach::Chat.where(user_id: ids).delete_all
    users.delete_all
  end

  def user(name)
    User.create!(email: "#{name}@#{DOMAIN}", name: "Cable #{name}", password: SecureRandom.hex(16))
  end

  def check(ok, what)
    abort "cable cross-check: #{what}" unless ok
  end

  def mark = File.exist?(@journal) ? File.size(@journal) : 0

  def cookie(user)
    session = { "session_id" => SecureRandom.hex(16),
                "warden.user.user.key" => [ [ user.id ], user.authenticatable_salt ] }
    env = Rack::MockRequest.env_for("https://example.test/")
    jar = ActionDispatch::Request.new(Rails.application.env_config.merge(env)).cookie_jar
    jar.encrypted["_cvcraft_session"] = { value: session }
    "_cvcraft_session=#{Rack::Utils.escape(jar['_cvcraft_session'])}"
  end

  # --- the sessions ---

  def transcript(base)
    @base = base
    @steps = []
    handshakes
    unauthorized(nil, "signed out")
    unauthorized(@cookies[:stale], "password changed")
    signed_in
    @steps
  end

  def handshakes
    head, body = plain("GET /cable HTTP/1.1\r\nHost: #{host}\r\nConnection: close\r\n\r\n")
    @steps << [ "plain GET", [ head.lines.first.strip, body ] ]
    socket, head = open(origin: "https://evil.test")
    length = head[/^content-length: *(\d+)/i, 1].to_i
    @steps << [ "another origin", [ head.lines.first.strip, socket.read(length).to_s ] ]
    socket.close
    [ "actioncable-unsupported, actioncable-v1-json", nil, "foo" ].each do |protocols|
      socket, head = open(cookie: @cookies[:a], protocols:)
      @steps << [ "handshake offering #{protocols.inspect}", [ handshake(head), next_frames(socket, 1) ] ]
      socket.close
    end
  end

  def unauthorized(cookie, label)
    socket, head = open(cookie:)
    frames = next_frames(socket, 2, wait: 3)
    @steps << [ label, [ handshake(head), frames ] ]
    socket.close
  end

  def signed_in
    socket, = open(cookie: @cookies[:a])
    @pings = []
    started = Time.now
    @steps << [ "welcome", next_frames(socket, 1) ]
    chat = ->(id, channel: "Coach::ChatChannel") { { channel:, chat_id: id }.to_json }
    mine = chat.(@chat.id)
    command = ->(label, text, expect) { @steps << [ label, step(socket, text, expect) ] }
    subscribe = ->(label, identifier, expect) { command.(label, { command: "subscribe", identifier: }.to_json, expect) }
    subscribe.("own chat", mine, 1)
    subscribe.("own chat again", mine, 0)
    subscribe.("another user's chat", chat.(@theirs.id), 1)
    subscribe.("another user's chat again", chat.(@theirs.id), 1)
    subscribe.("no such chat", chat.(0), 1)
    subscribe.("the other chat as a string", chat.(@other.id.to_s), 1)
    subscribe.("own chat as ' <id>abc'", chat.(" #{@chat.id}abc"), 1)
    subscribe.("own chat with :: in front", chat.(@chat.id, channel: "::Coach::ChatChannel"), 1)
    subscribe.("a string that is no number", chat.("abc"), 1)
    subscribe.("null", chat.(nil), 1)
    subscribe.("no chat_id", { channel: "Coach::ChatChannel" }.to_json, 1)
    subscribe.("out of range", chat.("99999999999999999999"), 1)
    subscribe.("negative", chat.(-1), 1)
    subscribe.("true", chat.(true), 1)
    subscribe.("a float", chat.(@chat.id.to_f), 1)
    subscribe.("a float with a fraction", chat.(@other.id + 0.7), 1)
    subscribe.("a float out of range", chat.(1e300), 1)
    subscribe.("a hash", chat.({ a: 1 }), 1)
    subscribe.("ApplicationCable::Channel", { channel: "ApplicationCable::Channel" }.to_json, 1)
    subscribe.("::ApplicationCable::Channel", { channel: "::ApplicationCable::Channel", x: 1 }.to_json, 1)
    subscribe.("ActionCable::Channel::Base", { channel: "ActionCable::Channel::Base" }.to_json, 0)
    subscribe.("an unknown channel", { channel: "Nope" }.to_json, 0)
    subscribe.("a channel that is a number", { channel: 5 }.to_json, 0)
    subscribe.("an identifier that is not JSON", "nope", 0)
    subscribe.("an identifier that is an array", "[1]", 0)
    command.("an identifier that is not a string", { command: "subscribe", identifier: { channel: "Coach::ChatChannel", chat_id: @chat.id } }.to_json, 0)
    command.("not JSON", "not json", 0)
    command.("an array", "[1]", 0)
    command.("an unknown command", { command: "bogus", identifier: mine }.to_json, 0)
    command.("a message", { command: "message", identifier: mine, data: { action: "speak" }.to_json }.to_json, 0)
    command.("unsubscribing from nothing", { command: "unsubscribe", identifier: "nope" }.to_json, 0)
    broadcast("a broadcast to the chat", @chat, 3)
    broadcast("a broadcast to the other chat", @other, 1)
    broadcast("a broadcast to another user's chat", @theirs, 0)
    command.("unsubscribing", { command: "unsubscribe", identifier: mine }.to_json, 0)
    broadcast("a broadcast after unsubscribing", @chat, 2)
    subscribe.("own chat after unsubscribing", mine, 1)
    broadcast("a broadcast after subscribing again", @chat, 3)
    sleep [ 3.5 - (Time.now - started), 0 ].max
    step(socket, nil, 0)
    check @pings.any? { |at| (at - Time.now.to_i).abs <= 10 }, "#{@base}: no ping with the time: #{@pings}"
    socket.write(close_frame(1000, "bye"))
    @steps << [ "the client's close", collect(socket, 1) ]
    socket.close
  end

  def broadcast(label, chat, expect)
    ActionCable.server.broadcast("coach:#{chat.id}", { type: "chunk", text: "<b>a & b</b> مرحبا  ", n: 1.5,
                                                       chat: chat.id, nested: { list: [ 1, 2.0, nil, true ] } })
    @steps << [ label, collect(@socket_for_broadcast, expect) ]
  end

  # --- the wire ---

  def host = "#{@base.host}:#{@base.port}"

  def plain(request)
    socket = TCPSocket.new(@base.host, @base.port)
    socket.write(request)
    head, body = socket.read.split("\r\n\r\n", 2)
    socket.close
    [ head, body ]
  end

  def open(cookie: nil, origin: "https://#{host}", protocols: "actioncable-v1-json, actioncable-unsupported")
    socket = TCPSocket.new(@base.host, @base.port)
    key = SecureRandom.base64(16)
    request = +"GET /cable HTTP/1.1\r\nHost: #{host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" \
                "Sec-WebSocket-Key: #{key}\r\nSec-WebSocket-Version: 13\r\nOrigin: #{origin}\r\n"
    request << "Sec-WebSocket-Protocol: #{protocols}\r\n" if protocols
    request << "Cookie: #{cookie}\r\n" if cookie
    socket.write("#{request}\r\n")
    head = +""
    head << socket.readpartial(1) until head.end_with?("\r\n\r\n")
    check head.start_with?("HTTP/1.1 101") || origin != "https://#{host}", "#{@base}: no upgrade: #{head.lines.first}"
    if head.start_with?("HTTP/1.1 101")
      accept = head[/^sec-websocket-accept: *(\S+)/i, 1]
      check accept == Base64.strict_encode64(Digest::SHA1.digest(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")),
            "#{@base}: Sec-WebSocket-Accept #{accept}"
    end
    @socket_for_broadcast = socket
    [ socket, head ]
  end

  # The status and the WebSocket headers, names in lower case (Accept checked in `open`).
  def handshake(head)
    lines = head.split("\r\n")
    headers = lines.drop(1).map { |l| l.split(":", 2).map(&:strip) }.to_h { |k, v| [ k.downcase, v ] }
    [ lines.first, headers["upgrade"]&.downcase, headers["connection"]&.downcase, headers["sec-websocket-protocol"] ]
  end

  def step(socket, text, expect)
    write_frame(socket, text) if text
    collect(socket, expect)
  end

  # The frames that come within a while: until `expect` of them and 0.3 s more, at most 3 s.
  def collect(socket, expect)
    frames = next_frames(socket, expect, wait: 3)
    frames += next_frames(socket, 100, wait: expect.zero? ? 0.8 : 0.3)
    frames.sort
  end

  def next_frames(socket, count, wait: 3)
    deadline = Time.now + wait
    frames = []
    while frames.size < count
      frame = read_frame(socket, deadline)
      break unless frame

      frames << frame
      break if frame.start_with?("close:") || frame == "eof"
    end
    frames
  end

  # A text frame's payload, "close:<code>:<reason>", "eof", or nil past the deadline. Pings are
  # kept aside; a close from the server is answered.
  def read_frame(socket, deadline)
    loop do
      return nil unless IO.select([ socket ], nil, nil, [ deadline - Time.now, 0 ].max)

      head = socket.read(2)
      return "eof" if head.nil? || head.bytesize < 2

      first, second = head.bytes
      length = second & 0x7f
      length = socket.read(2).unpack1("n") if length == 126
      length = socket.read(8).unpack1("Q>") if length == 127
      payload = length.zero? ? +"" : socket.read(length)
      case first & 0x0f
      when 0x8
        code, reason = payload.unpack("na*")
        socket.write(close_frame(code || 1000, "")) rescue nil
        return "close:#{code}:#{reason}"
      when 0x1
        text = payload.force_encoding(Encoding::UTF_8)
        data = JSON.parse(text) rescue {}
        if data.is_a?(Hash) && data["type"] == "ping"
          @pings&.push(data["message"])
          next
        end
        return text
      end
    end
  end

  def mask(bytes)
    key = SecureRandom.random_bytes(4).bytes
    key.pack("C*") + bytes.bytes.each_with_index.map { |b, i| b ^ key[i % 4] }.pack("C*")
  end

  def write_frame(socket, text)
    bytes = text.b
    header = [ 0x81 ].pack("C")
    header << (bytes.bytesize < 126 ? [ 0x80 | bytes.bytesize ].pack("C") : [ 0x80 | 126, bytes.bytesize ].pack("Cn"))
    socket.write(header + mask(bytes))
  end

  def close_frame(code, reason)
    payload = [ code ].pack("n") + reason.b
    [ 0x88, 0x80 | payload.bytesize ].pack("CC") + mask(payload)
  end
end

CableCrossCheck.run
