# frozen_string_literal: true

# The buying cases' recording state (rust/README.md, Buying): what POST /profile/redeem_coupon and
# POST /credits/purchase write besides the wallet rows fixtures/db-dump.sql prints, reset before
# every server start and printed after every request, so record and replay compare Rust's writes
# with Rails' (the redemption sets in Redis, the rate-limit counters in Solid Cache).
#
#   ruby rust/fixtures/buy_state.rb reset   (fixtures/db-reset.sh, after otp_state.rb)
#   ruby rust/fixtures/buy_state.rb dump    (fixtures/db-dump.sh)
#
# Same environment and helpers as otp_state.rb. Touches only rust/fixtures/coupons.yml's
# `coupon:redemptions:*` sets and the `profiles:coupon` and `credits:purchase` rate limits of
# billing.rb's users.
require_relative "otp_state"
require "yaml"

module BuyState
  # billing.rb's users, and the one whose coupon counter starts at the limit (5). The purchase
  # limit lasts a minute, shorter than a recording: its cases count up to it themselves.
  USER_IDS = (3_000_000_011..3_000_000_019).to_a
  LIMITED_USER_ID = 3_000_000_018
  LIMITS = { "profiles:coupon" => 600, "credits:purchase" => 60 }.freeze
  PRESEEDED = %w[profiles:coupon].freeze
  PRESEEDED_FOR = 3 * 3600

  module_function

  def codes
    YAML.load_file(File.expand_path("coupons.yml", __dir__)).fetch("coupons").keys
  end

  def keys
    LIMITS.keys.flat_map { |scope| USER_IDS.map { |id| "production:rate-limit:#{scope}:#{id}" } }
  end

  def reset
    OtpState.redis { |r| codes.each { |code| r.call("DEL", "coupon:redemptions:#{code}") } }
    now = Time.now.utc.to_f
    sql = +"BEGIN;\n"
    sql << "DELETE FROM solid_cache_entries WHERE key IN (#{keys.map { |k| "'\\x#{k.unpack1('H*')}'::bytea" }.join(', ')});\n"
    PRESEEDED.each do |scope|
      key = "production:rate-limit:#{scope}:#{LIMITED_USER_ID}"
      # Live for 3 hours, not the 10-minute window: the coupon cases can start more than 10
      # minutes into a recording, and the limited user must still be at the limit then.
      value = "\x00\x11".b + [ 1, now + PRESEEDED_FOR, -1 ].pack("CEl<") + Marshal.dump(5)
      sql << "INSERT INTO solid_cache_entries (key, value, key_hash, byte_size, created_at) VALUES " \
             "('\\x#{key.unpack1('H*')}', '\\x#{value.unpack1('H*')}', #{OtpState.key_hash(key)}, " \
             "#{key.bytesize + value.bytesize + 140}, CURRENT_TIMESTAMP);\n"
    end
    sql << "COMMIT;\n"
    OtpState.psql(OtpState.cache_database, sql)
  end

  def dump
    now = Time.now.utc.to_f
    out = [ "coupon redemptions:" ]
    OtpState.redis do |r|
      codes.each { |code| out << "  #{code[0, 12]} #{r.call('SMEMBERS', "coupon:redemptions:#{code}").sort.join(',')}" }
    end
    out << "buy rate limits:"
    list = keys.map { |k| "'\\x#{k.unpack1('H*')}'::bytea" }.join(", ")
    OtpState.psql(OtpState.cache_database, <<~SQL).each_line do |line|
      SELECT encode(key, 'hex'), encode(value, 'hex'), key_hash, byte_size
      FROM solid_cache_entries WHERE key IN (#{list}) ORDER BY key
    SQL
      key_hex, hex, hash, size = line.chomp.split("|")
      key = [ key_hex ].pack("H*").force_encoding(Encoding::UTF_8)
      value = [ hex ].pack("H*")
      type, expires_at, version = value.unpack("@2CEl<")
      count = OtpState.marshal_integer(value.byteslice(15..))
      ttl = expires_at - now
      within = LIMITS.fetch(key.split(":")[2, 2].join(":"))
      # Not whether it is still live: a recording outlasts both windows, so that flips with timing.
      out << "  #{key} count=#{count} type=#{type} version=#{version} " \
             "ttl<=#{within}=#{ttl <= within} hash_ok=#{hash.to_i == OtpState.key_hash(key)} " \
             "size_ok=#{size.to_i == key.bytesize + value.bytesize + 140}"
    end
    puts out
  end
end

case ARGV.first
when "reset" then BuyState.reset
when "dump" then BuyState.dump
else abort "usage: ruby rust/fixtures/buy_state.rb reset|dump"
end
