# What the app's two PDF services give each fixture PDF, for pdf_reader's tests:
#   bundle exec rails runner rust/fixtures/pdf_text/expected.rb [dir_or_files...] > out.json
# With no arguments: files/*.pdf and public/generated_cvs/*.pdf into expected.json.
require "json"
require "timeout"

here = __dir__
paths = ARGV.flat_map { |a| File.directory?(a) ? Dir["#{a}/*.pdf"].sort : [ a ] }
default = paths.empty?
paths = Dir["#{here}/files/*.pdf"].sort + Dir[Rails.root.join("public/generated_cvs/*.pdf").to_s].sort if default

def outcome
  { "ok" => Timeout.timeout(20) { yield } }
rescue Exception => e # rubocop:disable Lint/RescueException
  { "error" => e.class.name }
end

result = paths.to_h do |path|
  key = default ? path.sub("#{Rails.root}/", "") : path
  import = outcome { CvPdfImportService.new(path).parse.transform_keys(&:to_s) }
  analysis = outcome { LinkedinPdfParserService.new(path).parse }
  [ key, { "import" => import, "analysis" => analysis } ]
end
json = JSON.pretty_generate(result)
default ? File.write("#{here}/expected.json", json + "\n") : puts(json)
