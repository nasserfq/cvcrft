# Finds or creates the account for an email address that proved itself:
# shared by the email-code sign-in and the test login.
module OtpUser
  private

  # The name always passes validation, so a sign-up can't fail after the
  # code is used up.
  def find_or_create_otp_user(email)
    User.find_or_create_by!(email: email) do |u|
      u.password = SecureRandom.hex(16) # Random password since we're using OTP
      u.password_confirmation = u.password
      u.name = otp_sign_up_name(email)
    end
  rescue ActiveRecord::RecordNotUnique, ActiveRecord::RecordInvalid
    # Another sign-in (e.g. Google) created the account at the same moment.
    User.find_by(email: email) || raise
  end

  # Same fallback as social sign-in when the email prefix is too short.
  def otp_sign_up_name(email)
    prefix = email.split("@").first.to_s.strip
    prefix.length >= 2 ? prefix.truncate(100, omission: "") : t("social_auth.default_name")
  end
end
