require "test_helper"

class TestLoginsControllerTest < ActionDispatch::IntegrationTest
  TOKEN = "t" * 40
  ENV_KEYS = %w[TEST_LOGIN_TOKEN TEST_USER_EMAIL BILLING_ENABLED BILLING_TESTERS COACH_ENABLED COACH_TESTERS
                SEERA_APPLY_ENABLED SEERA_APPLY_TESTERS].freeze

  setup do
    @saved_env = ENV_KEYS.index_with { |key| ENV[key] }
    ENV_KEYS.each { |key| ENV.delete(key) }
  end

  teardown do
    @saved_env.each { |key, value| value.nil? ? ENV.delete(key) : ENV[key] = value }
  end

  def enable(email: "tester@example.com", token: TOKEN)
    ENV["TEST_LOGIN_TOKEN"] = token
    ENV["TEST_USER_EMAIL"] = email
  end

  def signed_in?
    get auth_status_url
    response.parsed_body["authenticated"]
  end

  test "404 for both verbs when no env is set" do
    get test_login_url
    assert_response :not_found

    post test_login_url, params: { token: TOKEN }
    assert_response :not_found
  end

  test "404 when the token is shorter than 32 characters" do
    enable(token: "x" * 31)

    get test_login_url
    assert_response :not_found

    post test_login_url, params: { token: "x" * 31 }
    assert_response :not_found
    assert_not signed_in?
  end

  test "404 when the email is missing" do
    ENV["TEST_LOGIN_TOKEN"] = TOKEN

    get test_login_url
    assert_response :not_found
  end

  test "page renders with noindex and no-store when enabled" do
    enable

    get test_login_url
    assert_response :success
    assert_select "meta[name=robots][content='noindex,nofollow']"
    assert_select "input[type=password][name=token]"
    assert_equal "no-store", response.headers["Cache-Control"]
  end

  test "wrong token is a 401 and signs nobody in" do
    enable

    assert_no_difference "User.count" do
      post test_login_url, params: { token: "wrong" }
    end

    assert_response :unauthorized
    assert_select "[role=alert]", text: I18n.t("ux_i18n.test_login.invalid", locale: :ar)
    assert_not signed_in?
  end

  test "right token creates the configured user, records consent and signs in" do
    enable(email: "new-tester@example.com")

    assert_difference "User.count", 1 do
      post test_login_url, params: { token: TOKEN }
    end

    assert_redirected_to new_resume_path
    user = User.find_by!(email: "new-tester@example.com")
    assert user.privacy_accepted_at.present?
    assert_equal PrivacyPolicy::VERSION, user.privacy_policy_version
    assert signed_in?
    assert_equal user.email, response.parsed_body.dig("user", "email")
  end

  test "right token signs in an existing user without touching earlier consent" do
    user = users(:one)
    accepted_at = 3.days.ago.change(usec: 0)
    user.update_columns(privacy_accepted_at: accepted_at)
    enable(email: user.email)

    assert_no_difference "User.count" do
      post test_login_url, params: { token: TOKEN }
    end

    assert_redirected_to new_resume_path
    assert_equal accepted_at, user.reload.privacy_accepted_at
    assert_equal user.email, (get(auth_status_url) && response.parsed_body.dig("user", "email"))
  end

  test "configured email matches case-insensitively" do
    user = users(:one)
    enable(email: "  #{user.email.upcase} ")

    assert_no_difference "User.count" do
      post test_login_url, params: { token: TOKEN }
    end

    assert_redirected_to new_resume_path
    assert TestLogin.user?(user)
    assert TestLogin.user?(user.email.upcase)
  end

  test "valid_token? is false for wrong, empty and nil tokens" do
    enable

    assert TestLogin.valid_token?(TOKEN)
    assert_not TestLogin.valid_token?("#{TOKEN}x")
    assert_not TestLogin.valid_token?("")
    assert_not TestLogin.valid_token?(nil)
  end

  test "flag helpers are true for the test user and false for others" do
    tester = users(:one)
    other = users(:two)

    [ Billing, Coach, JobApplications ].each do |flag|
      assert_not flag.enabled_for?(tester), "#{flag} before enabling"
    end

    enable(email: tester.email)

    [ Billing, Coach, JobApplications ].each do |flag|
      assert flag.enabled_for?(tester), "#{flag} for the test user"
      assert_not flag.enabled_for?(other), "#{flag} for another user"
    end
  end
end
