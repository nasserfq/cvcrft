# /test-login: signs in the one test account (TestLogin.email) with the
# TEST_LOGIN_TOKEN secret instead of an emailed code. 404 while it is off.
class TestLoginsController < ApplicationController
  include OtpUser

  layout false

  before_action :require_enabled
  before_action :no_store

  rate_limit to: 5, within: 10.minutes, only: :create, name: "test-login-ip",
             with: -> { render_form t("ux_i18n.auth.too_many_attempts"), :too_many_requests }

  def show
    render_form
  end

  def create
    unless TestLogin.valid_token?(params[:token])
      Rails.logger.warn "[test-login] rejected token from ip=#{request.remote_ip}"
      render_form t("ux_i18n.test_login.invalid"), :unauthorized
      return
    end

    user = find_or_create_otp_user(TestLogin.email)
    user.record_privacy_consent! if user.privacy_accepted_at.blank?

    sign_in(:user, user)
    Rails.logger.warn "[test-login] signed in test user id=#{user.id}"

    redirect_to new_resume_path
  end

  private

  def require_enabled
    head :not_found unless TestLogin.enabled?
  end

  def no_store
    response.headers["Cache-Control"] = "no-store"
  end

  def render_form(error = nil, status = :ok)
    render :show, locals: { error: error }, status: status
  end
end
