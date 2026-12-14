# Rails' error pages in the visitor's language. PublicExceptions sends
# public/<status>.<I18n.locale>.html when it exists, else public/<status>.html,
# but the controller's locale is gone by the time an exception reaches it (and
# a routing error never had one). So the locale is read again here, as
# ApplicationController#extract_locale reads it minus the user: ?locale=, else
# the locale cookie, else Arabic. public/404.en.html is the English-first 404.
# The Rust front door picks the same file (rust/app/src/units/html/mod.rs,
# NotFoundPages).
class LocalizedPublicExceptions < ActionDispatch::PublicExceptions
  def call(env)
    I18n.with_locale(locale_for(ActionDispatch::Request.new(env))) { super }
  end

  private

  def locale_for(request)
    locales = I18n.available_locales.map(&:to_s)
    [ request.query_parameters["locale"], request.cookies["locale"] ].map(&:to_s).find { |locale| locales.include?(locale) } || "ar"
  rescue StandardError
    "ar"
  end
end
