require "test_helper"

# The app layout follows the visitor's theme (shared/_theme_boot) instead of
# forcing dark, and the nav offers a labelled light/dark switch in both languages.
class ThemeMarkupTest < ActionDispatch::IntegrationTest
  setup do
    sign_in users(:one)
  end

  teardown do
    ENV.delete("BILLING_ENABLED")
  end

  test "a layout page boots the theme instead of hard-coding dark" do
    get resumes_path(locale: "ar")

    assert_response :success
    assert_select "html[lang=ar][dir=rtl]"
    assert_no_match(/\bdark\b/, css_select("html").first["class"].to_s)
    assert_select "head > script:first-child", text: /seera-theme/
    assert_select "meta[name=theme-color][media]", count: 2
    assert_select "#sr-nav-sentinel[aria-hidden=true]"
  end

  test "the nav has a labelled theme toggle in Arabic and English" do
    { "ar" => "تبديل المظهر", "en" => "Switch theme" }.each do |locale, label|
      get resumes_path(locale: locale)

      assert_response :success
      assert_select "#sr-nav [data-sr-theme-toggle][aria-label=?][aria-pressed]", label
      assert_select "#mobile-menu [data-sr-theme-toggle][aria-label=?]", label
    end
  end

  test "keeps the header hooks other tests and scripts rely on" do
    ENV["BILLING_ENABLED"] = "true"

    get resumes_path

    assert_response :success
    assert_select "#sr-nav header a[href=?][aria-current=page]", resumes_path
    assert_select "header form[action='/auth/logout']"
    assert_select "a[data-testid=header-credit-chip][href=?]", credits_path
    assert_select "a[data-testid=mobile-credit-chip][href=?]", credits_path
    assert_select "#mobileMenuBtn[aria-controls=mobile-menu]"
    assert_select "#mobile-menu #closeMobileMenu"
    assert_select "footer a[href='/cv-templates']"
  end
end
