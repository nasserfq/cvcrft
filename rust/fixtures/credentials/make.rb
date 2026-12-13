# Credentials files as Rails writes them, for rails_session::credentials' tests:
#   bundle exec ruby rust/fixtures/credentials/make.rb
# Each <case>/config/credentials.yml.enc is encrypted with the dummy key in KEY (not a secret).
require "bundler/setup"
require "active_support"
require "active_support/encrypted_configuration"
require "fileutils"

KEY = "00112233445566778899aabbccddeeff".freeze
CASES = {
  "plain" => "secret_key_base: not-a-secret\naws:\n  bucket: x\n",
  "column_keys" => "active_record_encryption:\n  primary_key: not-a-secret\n  key_derivation_salt: x\n",
  "salt_only" => "active_record_encryption:\n  key_derivation_salt: x\n"
}.freeze

CASES.each do |name, yaml|
  dir = File.join(__dir__, name, "config")
  FileUtils.mkdir_p(dir)
  path = File.join(dir, "credentials.yml.enc")
  FileUtils.rm_f(path)
  config = ActiveSupport::EncryptedConfiguration.new(
    config_path: path, key_path: File.join(dir, "absent.key"), env_key: "RUST_FIXTURE_KEY", raise_if_missing_key: true
  )
  ENV["RUST_FIXTURE_KEY"] = KEY
  config.write(yaml)
  raise "#{name} does not read back" unless config.read == yaml
end
