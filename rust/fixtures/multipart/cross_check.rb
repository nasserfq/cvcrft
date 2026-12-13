# units::multipart against Rack 3.2 and ActionDispatch on generated bodies (rust/fixtures/multipart-cross-check):
#   bundle exec ruby rust/fixtures/multipart/cross_check.rb make DIR [COUNT]   bodies and their Content-Type
#   bundle exec ruby rust/fixtures/multipart/cross_check.rb check DIR RUST_JSON
# `make` writes browser-shaped bodies and seeded variations of them (header spacing and case, quoting,
# odd file names, boundaries in the data, cut bodies...). `check` parses each as Rails does
# (Rack::Multipart, then ActionDispatch's UploadedFile) and fails where Rust read a body and got
# anything else.
require "bundler/setup"
require "rack"
require "action_dispatch"
require "digest"
require "json"
require "fileutils"

BOUNDARY = "----WebKitFormBoundaryAbC123xyz"

def body(parts, boundary: BOUNDARY, ending: "--\r\n")
  out = +"".b
  parts.each { |head, data| out << "--#{boundary}\r\n".b << head.b << "\r\n\r\n".b << data.b << "\r\n".b }
  out << "--#{boundary}#{ending}".b
end

def field(name, value) = [ "Content-Disposition: form-data; name=\"#{name}\"", value ]

def file(name, filename, type, data)
  head = "Content-Disposition: form-data; name=\"#{name}\"; filename=\"#{filename}\""
  head += "\r\nContent-Type: #{type}" if type
  [ head, data ]
end

MUTATIONS = [
  ->(b, r) { b.sub("Content-Disposition: ", [ "Content-Disposition:", "content-disposition: ", "Content-Disposition:  " ].sample(random: r)) },
  ->(b, r) { b.sub("Content-Type: ", [ "Content-Type:", "content-type: ", "Content-Type:\t" ].sample(random: r)) },
  ->(b, r) { b.sub(/name="(\w+)"/) { "name=#{[ "\"#{$1}[]\"", "\"#{$1}[a]\"", $1, "\"\"", "\"#{$1}\"; x=\"1\"" ].sample(random: r)}" } },
  ->(b, r) { b.sub(/filename="[^"]*"/) { "filename=\"#{[ "", " ", "a%20b.pdf", "C:\\\\x\\\\cv.pdf", "dir/cv.pdf", "a\"b.pdf", "cv.pdf ", "é.pdf", "%zz.pdf", "a\\\"b.pdf" ].sample(random: r)}\"".b } },
  ->(b, r) { b.sub(/filename="([^"]*)"/n) { "filename*=UTF-8''#{$1}".b } },
  ->(b, r) { b.byteslice(0, r.rand(b.bytesize)) },
  ->(b, r) { b.sub("\r\n\r\n", [ "\r\nContent-ID: x\r\n\r\n", "\r\n X-Fold: y\r\n\r\n", "\r\nX-Other: z\r\n\r\n" ].sample(random: r)) },
  ->(b, r) { "preamble\r\n" + b },
  ->(b, r) { b + [ "epilogue", "\r\n", "--\r\n" ].sample(random: r) },
  ->(b, r) { b.sub("%PDF", "%PDF\r\n--#{BOUNDARY}x") },
  ->(b, r) { b.sub("%PDF", "--#{BOUNDARY}\r\n") },
  ->(b, r) { b.sub("%PDF", "\r\n--#{BOUNDARY}--") },
  ->(b, r) { b.sub("value", [ "\xff\xfe".b, "a\0b", "", " \r\n " ].sample(random: r)) },
  ->(b, r) { b.sub("Content-Type: application/pdf", [ "Content-Type: text/plain; charset=latin1", "Content-Type: application/pdf; x=1", "Content-Type:  application/pdf " ].sample(random: r)) },
  ->(b, r) { b.gsub("\r\n", [ "\n", "\r\n", "\r\r\n" ].sample(random: r)) },
  ->(b, r) { b.sub(/name="token"/, "name=\"pdf_file\"") }
].freeze

def make(dir, count)
  FileUtils.mkdir_p(dir)
  r = Random.new(42)
  bases = [
    body([ field("token", "value"), file("pdf_file", "سيرة cv.pdf", "application/pdf", "%PDF-1.4\r\n\r\nbinary\xff\x00".b) ]),
    body([ file("pdf_file", "cv.pdf", "application/pdf", "%PDF-1.4 x") ]),
    body([ field("token", "value"), field("target_job", "Eng <a> & b"), file("pdf_file", "cv.pdf", nil, "%PDF\r\n") ], ending: "--"),
    body([ field("token", "value") ])
  ]
  n = 0
  bases.each do |b|
    File.binwrite(File.join(dir, format("%05d.body", n)), b)
    n += 1
  end
  while n < count
    b = bases.sample(random: r).dup
    rand_times = 1 + r.rand(2)
    rand_times.times { b = MUTATIONS.sample(random: r).call(b.b, r).b }
    File.binwrite(File.join(dir, format("%05d.body", n)), b)
    n += 1
  end
  File.write(File.join(dir, "content-type"), "multipart/form-data; boundary=#{BOUNDARY}")
end

# What Rails' params hold for the body: strings, and UploadedFile's name, filename, type and data digest.
def rails_params(path, content_type)
  data = File.binread(path)
  env = Rack::MockRequest.env_for("/", method: "POST", input: data, "CONTENT_TYPE" => content_type,
                                       "CONTENT_LENGTH" => data.bytesize.to_s)
  params = ActionDispatch::Request.new(env).request_parameters
  params.to_h do |key, value|
    if value.is_a?(ActionDispatch::Http::UploadedFile)
      [ key, { "filename" => value.original_filename, "content_type" => value.content_type,
               "data" => Digest::SHA256.hexdigest(value.read), "valid" => value.original_filename.valid_encoding? } ]
    else
      [ key, value ]
    end
  end
rescue StandardError => e
  { "error" => e.class.name }
end

def check(dir, rust_json)
  content_type = File.read(File.join(dir, "content-type"))
  rust = JSON.parse(File.read(rust_json, encoding: "UTF-8"))
  read = 0
  wrong = []
  rust.each do |name, parsed|
    next if parsed.nil?

    read += 1
    expected = rails_params(File.join(dir, name), content_type)
    got = parsed["fields"].dup
    if (u = parsed["upload"])
      got[u["name"]] = { "filename" => u["filename"], "content_type" => u["content_type"], "data" => u["data"], "valid" => true }
    end
    wrong << "#{name}: Rust #{got} / Rails #{expected}" unless got == expected
  end
  puts "multipart: #{rust.size} bodies, #{read} read as Rack, #{rust.size - read} left to Rails, #{wrong.size} different"
  abort wrong.first(10).join("\n") unless wrong.empty?
end

case ARGV[0]
when "make" then make(ARGV.fetch(1), Integer(ARGV.fetch(2, "3000")))
when "check" then check(ARGV.fetch(1), ARGV.fetch(2))
else abort "usage: cross_check.rb make DIR [COUNT] | check DIR RUST_JSON"
end
