require "test_helper"

# shared/_theme_boot runs first in every <head>: it picks light or dark before
# the first paint, from a saved choice or the OS, and keeps .dark in sync.
class ThemeBootPartialTest < ActionView::TestCase
  def boot
    render partial: "shared/theme_boot"
    Nokogiri::HTML5.fragment(rendered)
  end

  test "the script reads the saved choice and falls back to the OS setting" do
    script = boot.at_css("script").text

    assert_includes script, "localStorage.getItem('seera-theme')"
    assert_includes script, "prefers-color-scheme: dark"
    assert_includes script, "setAttribute('data-theme',t)"
    assert_includes script, "classList.toggle('dark',t==='dark')"
  end

  test "pairs a light and a dark theme-color meta" do
    metas = boot.css("meta[name=theme-color]")

    assert_equal 2, metas.size
    assert_equal({ "(prefers-color-scheme: light)" => "#ffffff", "(prefers-color-scheme: dark)" => "#050a07" },
                 metas.to_h { |m| [ m["media"], m["content"] ] })
  end

  test "carries no server values, so edge-cached pages stay correct" do
    render partial: "shared/theme_boot"

    assert_not_includes rendered, "07120D"
    assert_no_match(/csrf|authenticity|user/i, rendered)
  end
end
