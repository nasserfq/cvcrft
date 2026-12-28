require "test_helper"

# Seera is green with gold accents (docs/design-system.md). Gold comes from the
# --sr-gold* variables or the gold utilities; the hex and rgb values live only
# in those token definitions and in public/*.html, which are served without the
# app's CSS. The retired golds and the old forced-dark colours must not come
# back. Emails and PDF/ATS CV templates are printed or mailed, not themed, so
# they keep their own palette.
class BrandColoursTest < ActiveSupport::TestCase
  ROOTS = %w[app frontend packs public].freeze
  EXTENSIONS = %w[.erb .html .css .js .jsx .rb .json .yml].freeze
  SKIPPED = [
    %r{\Afrontend/assets/builds/},
    %r{\Afrontend/vendor/},
    %r{\Apublic/(vite|assets)},
    %r{/emails/},
    %r{\Apacks/accounts/app/services/seera_email\.rb\z},
    %r{/ats_templates/},
    %r{/generate_pdf\.html\.erb\z},
    %r{\Aapp/views/home/download_pdf\.html\.erb\z}
  ].freeze
  TOKENS_FILE = "frontend/assets/stylesheets/application.tailwind.css".freeze
  GOLD = /d6b877|f1dfae|9a7a2e|e3c98a|b8923f|214, ?184, ?119|241, ?223, ?174|227, ?201, ?138|184, ?146, ?63|154, ?122, ?46/i
  GOLD_TOKEN = /\A\s*--sr-gold(-[a-z0-9]+)?:\s*#\h{6};\s*\z/
  RETIRED = /c9a65e|a8842f|6f5418|c8a96a|200, ?169, ?106|238, ?243, ?238|#eef3ee/i
  FORCED_DARK = [ /<html[^>]*class="[^"]*\bdark\b/, /theme-color" content="#07/ ].freeze

  test "gold is hard-coded only in the --sr-gold tokens and the public pages" do
    hits = each_line.filter_map do |path, number, line|
      next unless line.match?(GOLD)
      next if path == TOKENS_FILE && line.match?(GOLD_TOKEN)
      next if path.match?(%r{\Apublic/[^/]+\.html\z})

      "#{path}:#{number}: #{line.strip}"
    end

    assert_empty hits, "Use var(--sr-gold*) or the gold utilities instead (docs/design-system.md):\n#{hits.join("\n")}"
  end

  test "no retired gold or old dark-only colours" do
    hits = each_line.filter_map do |path, number, line|
      "#{path}:#{number}: #{line.strip}" if line.match?(RETIRED)
    end

    assert_empty hits, "Use the --sr-* variables instead (docs/design-system.md):\n#{hits.join("\n")}"
  end

  test "no page forces the dark theme" do
    hits = each_line.filter_map do |path, number, line|
      "#{path}:#{number}: #{line.strip}" if FORCED_DARK.any? { |pattern| line.match?(pattern) }
    end

    assert_empty hits, "Render shared/theme_boot instead of forcing dark:\n#{hits.join("\n")}"
  end

  private

  def each_line
    return enum_for(:each_line) unless block_given?

    ROOTS.each do |root|
      Dir.glob(Rails.root.join(root, "**", "*")).sort.each do |file|
        next unless File.file?(file) && EXTENSIONS.include?(File.extname(file))

        path = Pathname(file).relative_path_from(Rails.root).to_s
        next if SKIPPED.any? { |pattern| path.match?(pattern) }

        File.foreach(file).with_index(1) { |line, number| yield path, number, line }
      end
    end
  end
end
