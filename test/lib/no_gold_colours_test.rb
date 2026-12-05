require "test_helper"

# The Seera UI is green only (docs/design-system.md). The old gold and the old
# forced-dark colours must not come back. The only amber left is --sr-warn, for
# real warnings. Emails and PDF/ATS CV templates are printed or mailed, not
# themed, so they keep their own palette.
class NoGoldColoursTest < ActiveSupport::TestCase
  ROOTS = %w[app packs public].freeze
  EXTENSIONS = %w[.erb .html .css .js .jsx .rb .json .yml].freeze
  SKIPPED = [
    %r{\Aapp/assets/builds/},
    %r{\Apublic/(vite|assets)},
    %r{/emails/},
    %r{\Apacks/accounts/app/services/seera_email\.rb\z},
    %r{/ats_templates/},
    %r{/generate_pdf\.html\.erb\z},
    %r{\Aapp/views/home/download_pdf\.html\.erb\z}
  ].freeze
  GOLD = /d6b877|c9a65e|a8842f|6f5418|c8a96a|214, ?184, ?119|200, ?169, ?106|238, ?243, ?238|#eef3ee/i
  ALLOWED = /\A\s*--sr-warn:\s*#d6b877;\s*\z/
  FORCED_DARK = [ /<html[^>]*class="[^"]*\bdark\b/, /theme-color" content="#07/ ].freeze

  test "no gold or old dark-only colours outside the --sr-warn definition" do
    hits = each_line.filter_map do |path, number, line|
      "#{path}:#{number}: #{line.strip}" if line.match?(GOLD) && !line.match?(ALLOWED)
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
