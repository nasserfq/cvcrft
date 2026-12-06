# One dedicated test account that signs in at /test-login with a shared token
# instead of an emailed code, so the owner and a browser agent can test the
# live site end to end. Off unless TEST_LOGIN_TOKEN (32+ characters) and
# TEST_USER_EMAIL are both set; both are deploy secrets, never in the repo.
module TestLogin
  MIN_TOKEN_LENGTH = 32

  def self.enabled?
    token.length >= MIN_TOKEN_LENGTH && email.present?
  end

  # Constant time: compares digests, so the length of the guess leaks nothing.
  def self.valid_token?(given)
    return false unless enabled?

    ActiveSupport::SecurityUtils.secure_compare(
      Digest::SHA256.hexdigest(given.to_s),
      Digest::SHA256.hexdigest(token)
    )
  end

  def self.email
    ENV.fetch("TEST_USER_EMAIL", "").strip.downcase
  end

  # Takes a user or an email address.
  def self.user?(user_or_email)
    return false unless enabled?

    address = user_or_email.respond_to?(:email) ? user_or_email.email : user_or_email
    address.to_s.strip.downcase == email
  end

  def self.token = ENV.fetch("TEST_LOGIN_TOKEN", "")
  private_class_method :token
end
