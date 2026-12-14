require "test_helper"

class PagesControllerTest < ActionDispatch::IntegrationTest
  VERSION_DATE = Date.iso8601(PrivacyPolicy::VERSION).strftime("%d/%m/%Y")

  test "privacy renders the Arabic policy by default" do
    get privacy_url(locale: "ar")

    assert_response :success
    assert_select "html[lang=ar][dir=rtl]"
    assert_includes response.body, "nasser@cvcrft.com"
    assert_includes response.body, "سدايا"
    assert_not_includes response.body, "حق تقديم شكوى"
    assert_includes response.body, VERSION_DATE
    assert_includes response.body, PrivacyPolicy::VERSION
    assert_not_includes response.body, "OpenAI"
  end

  test "privacy renders the English policy for the en locale" do
    get privacy_url(locale: "en")

    assert_response :success
    assert_select "html[lang=en][dir=ltr]"
    assert_select "h2", text: /Transfers outside Saudi Arabia/
    assert_includes response.body, "nasser@cvcrft.com"
    assert_includes response.body, "SDAIA"
    assert_not_includes response.body, "Right to complain"
    assert_includes response.body, VERSION_DATE
    assert_not_includes response.body, "OpenAI"
  end

  test "privacy names the processors and their locations" do
    get privacy_url(locale: "en")

    %w[netcup Bedrock SES Sentry PostHog Moyasar Jev].each do |name|
      assert_includes response.body, name
    end
  end

  test "privacy links to the terms" do
    get privacy_url(locale: "ar")

    assert_select "a[href=?]", terms_path
  end

  test "terms links to the privacy policy and shows the fixed date" do
    get terms_url

    assert_response :success
    assert_select "main a[href=?]", privacy_path
    assert_includes response.body, VERSION_DATE
    assert_not_includes response.body, "OpenAI"
  end

  test "terms renders the Arabic terms by default" do
    get terms_url(locale: "ar")

    assert_response :success
    assert_select "html[lang=ar][dir=rtl]"
    assert_select "h2", text: /مسؤوليات المستخدم/
    assert_select "link[rel=canonical][href=?]", "https://cvcrft.com/terms"
    assert_select "link[rel=alternate][hreflang=en][href=?]", "https://cvcrft.com/terms?locale=en"
  end

  test "terms renders the English terms for the en locale" do
    get terms_url(locale: "en")

    assert_response :success
    assert_select "html[lang=en][dir=ltr]"
    assert_select "title", text: "Terms and Conditions — Seera AI"
    assert_select "h2", text: /Limitation of liability/
    assert_select "link[rel=canonical][href=?]", "https://cvcrft.com/terms?locale=en"
    assert_select "main a[href=?]", privacy_path, text: "Privacy Policy"
    assert_includes response.body, "nasser@cvcrft.com"
    assert_includes response.body, VERSION_DATE
    assert_not_includes response.body, "مسؤوليات المستخدم"
  end

  test "legal pages render icons inline without the iconify runtime" do
    [ privacy_url(locale: "ar"), privacy_url(locale: "en"), terms_url, terms_url(locale: "en") ].each do |url|
      get url

      assert_response :success
      assert_not_includes response.body, "iconify-icon"
      assert_not_includes response.body, "cdn.jsdelivr.net/npm/iconify"
      assert_select "svg[aria-hidden=true]"
    end
  end

  test "privacy and terms keep the ambient background moving" do
    [ privacy_url(locale: "ar"), terms_url ].each do |url|
      get url

      assert_response :success
      assert_select "div[aria-hidden=true] .sr-orb1"
      assert_select "div[aria-hidden=true] svg.sr-spin"
    end
  end

  test "legal and SEO pages boot the shared theme instead of forcing dark" do
    [ privacy_url(locale: "ar"), privacy_url(locale: "en"), terms_url, "/cv-templates", "/cv-templates/software-engineer", "/cv-templates/riyadh/software-engineer?locale=en", "/jobs", "/jobs/riyadh" ].each do |url|
      get url

      assert_response :success
      assert_select "html.dark", count: 0
      assert_select "head > script:first-child", text: /seera-theme/
      assert_select "meta[name=theme-color][media]", count: 2
      assert_not_includes response.body, "classList.add('dark')"
    end
  end
end
