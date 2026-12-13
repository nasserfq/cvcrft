# frozen_string_literal: true

# The billing fixtures of the Rust port's recording (rust/README.md, Billing): users billing is on
# for (rust/rails-server names them in BILLING_TESTERS), their ledgers and credit purchases, with
# fixed ids and timestamps, and the requests in rust/inputs/billing.jsonl. seed.rb loads this file
# and calls RustBilling.seed! after its own rows; `seed.rb --billing-inputs FILE` writes the inputs.
#
# Moyasar answers through the recording's HTTP effect sink (MOYASAR_API_URL, bin/rust-record's
# --effect-response lines and rust/fixtures/moyasar/*.json), so every purchase below names the
# invoice whose canned answer it gets.
module RustBilling
  # The emails rust/rails-server puts in BILLING_TESTERS.
  USERS = {
    new: { id: 3_000_000_011, email: "rust-billing-new@example.test", name: "Rust Billing New", locale: "ar",
           password: :ar, credit_balance: 0 },
    en: { id: 3_000_000_012, email: "rust-billing-en@example.test", name: "Rust Billing", locale: "en",
          password: :en, credit_balance: 1234 },
    zero: { id: 3_000_000_013, email: "rust-billing-zero@example.test", name: "Rust Billing Zero", locale: "ar",
            password: :ar, credit_balance: 0 },
    # Asks for another locale than its saved one, which Rails then saves (Rails keeps that visit).
    switch: { id: 3_000_000_014, email: "rust-billing-switch@example.test", name: "Rust Billing Switch", locale: "en",
              password: :en, credit_balance: 0 },
    # Never seen by billing: its first résumé edit page grants the signup bonus (the header's chip).
    edit: { id: 3_000_000_015, email: "rust-billing-edit@example.test", name: "Rust Billing Edit", locale: "en",
            password: :en, credit_balance: 0 },
    # The coupon cases' users (rust/fixtures/coupons.yml), and one at both rate limits already.
    coupon: { id: 3_000_000_016, email: "rust-billing-coupon@example.test", name: "Rust Coupon", locale: "ar",
              password: :ar, credit_balance: 0 },
    coupon_en: { id: 3_000_000_017, email: "rust-billing-coupon-en@example.test", name: "Rust Coupon En",
                 locale: "en", password: :en, credit_balance: 3 },
    limit: { id: 3_000_000_018, email: "rust-billing-limit@example.test", name: "Rust Limit", locale: "en",
             password: :en, credit_balance: 0 },
    # A second Arabic coupon user: five tries in ten minutes each, as the coupon limit allows.
    coupon_ar: { id: 3_000_000_019, email: "rust-billing-coupon-ar@example.test", name: "Rust Coupon Ar",
                 locale: "ar", password: :ar, credit_balance: 0 }
  }.freeze

  # Where credit_purchases' sequence restarts on every seed, so the purchase a case creates gets
  # the same id in every run.
  NEXT_PURCHASE_ID = 3_000_010_500

  # A résumé each for the edit page's credit chip: a positive balance, zero after the bonus, none yet.
  RESUMES = { en: 3_000_030_001, zero: 3_000_030_002, edit: 3_000_030_003 }.freeze

  # A pending purchase per invoice answer (rust/fixtures/moyasar/<invoice>.json), and one paid.
  PURCHASES = {
    paid: { id: 3_000_010_001, invoice: "inv_rust_paid" },
    expired: { id: 3_000_010_002, invoice: "inv_rust_expired" },
    amount: { id: 3_000_010_003, invoice: "inv_rust_amount" },
    initiated: { id: 3_000_010_004, invoice: "inv_rust_initiated" },
    done: { id: 3_000_010_005, invoice: "inv_rust_done", status: "paid" },
    down: { id: 3_000_010_006, invoice: "inv_rust_down" },
    currency: { id: 3_000_010_007, invoice: "inv_rust_currency" },
    other_id: { id: 3_000_010_008, invoice: "inv_rust_other_id" },
    failed_other: { id: 3_000_010_009, invoice: "inv_rust_failed_other" },
    lower: { id: 3_000_010_010, invoice: "inv_rust_lower" },
    numeric: { id: 3_000_010_011, invoice: "4242" },
    no_invoice: { id: 3_000_010_012, invoice: nil },
    big: { id: 3_000_010_013, invoice: "inv_rust_big", pack: "credits_300" }
  }.freeze

  module_function

  def user_ids
    USERS.values.map { |u| u[:id] }
  end

  def emails
    USERS.values.map { |u| u[:email] }
  end

  def seed!
    database = ActiveRecord::Base.connection.current_database
    abort "#{database}: seed only the recording's database" unless database.match?(/\Acvcraft_rust_record(_\w+)?\z/)

    ActiveRecord::Base.transaction { seed_rows! }
  end

  def seed_rows!
    ids = user_ids
    CreditLedgerEntry.where(user_id: ids).delete_all
    CreditPurchase.where(user_id: ids).delete_all
    Resume.where(id: RESUMES.values).or(Resume.where(user_id: ids)).delete_all
    User.where(id: ids).delete_all
    USERS.each_value do |user|
      User.insert!(user.except(:password).merge(encrypted_password: RustSeed::PASSWORDS.fetch(user[:password]),
                                                created_at: RustSeed.at(0), updated_at: RustSeed.at(0)))
    end

    Resume.insert_all!(RESUMES.map.with_index do |(key, id), i|
      RustSeed.resume(id, USERS.fetch(key)[:id], complete_name: "Billing #{key}",
                      created_at: RustSeed.at(400 + i), updated_at: RustSeed.at(400 + i))
    end)

    en, zero = USERS[:en][:id], USERS[:zero][:id]
    reasons = %w[signup_bonus purchase coupon coach_message refund admin_adjustment overage_summary_translation
                 overage_jobs_translation overage_job_based_generation overage_document_ai overage_job_application]
    # 22 rows: the page lists the newest 20, the two at the same minute by id.
    rows = 22.times.map do |i|
      reason = reasons[i % reasons.size]
      amount = reason.start_with?("overage", "coach") ? -(i % 3 + 1) : (i + 1) * 10
      { id: 3_000_020_001 + i, user_id: en, amount: amount, balance_after: 1000 + i, reason: reason,
        idempotency_key: "rust-seed:#{en}:#{i}", metadata: {},
        created_at: RustSeed.at(100 + (i == 21 ? 20 : i)), updated_at: RustSeed.at(100 + i) }
    end
    rows << { id: 3_000_020_101, user_id: zero, amount: 10, balance_after: 10, reason: "signup_bonus",
              idempotency_key: "signup_bonus:#{zero}", metadata: {}, created_at: RustSeed.at(200), updated_at: RustSeed.at(200) }
    rows << { id: 3_000_020_102, user_id: zero, amount: -10, balance_after: 0, reason: "overage_document_ai",
              idempotency_key: "rust-seed:#{zero}:spent", metadata: { "kind" => "document_ai" },
              created_at: RustSeed.at(201), updated_at: RustSeed.at(201) }
    CreditLedgerEntry.insert_all!(rows)

    ActiveRecord::Base.connection.execute("SELECT setval('credit_purchases_id_seq', #{NEXT_PURCHASE_ID}, false)")
    CreditPurchase.insert_all!(PURCHASES.values.map do |purchase|
      pack = purchase.fetch(:pack, "credits_100")
      { id: purchase[:id], user_id: en, pack: pack, credits: Billing::PACKS.dig(pack, :credits),
        amount_halalas: Billing::PACKS.dig(pack, :amount_halalas), currency: "SAR",
        status: purchase.fetch(:status, "pending"), moyasar_invoice_id: purchase[:invoice],
        checkout_url: purchase[:invoice] && "https://checkout.moyasar.com/invoices/#{purchase[:invoice]}",
        paid_at: purchase[:status] == "paid" ? RustSeed.at(300) : nil, created_at: RustSeed.at(300), updated_at: RustSeed.at(300) }
    end)
  end

  def signed_in(key, **extra)
    user = USERS.fetch(key)
    password = RustSeed::PASSWORDS.fetch(user[:password])
    data = { "session_id" => Digest::MD5.hexdigest("rust-billing-#{key}"),
             "warden.user.user.key" => [ [ user[:id] ], password[0, 29] ],
             "_csrf_token" => Base64.urlsafe_encode64(Digest::SHA256.digest("rust-billing-#{key}"), padding: false) }
    RustSeed.session_cookie(data.merge(extra))
  end

  def inputs
    cases = []
    add = lambda do |name, path, cookie: nil, method: "GET", headers: {}, body: nil|
      headers = headers.merge("Cookie" => cookie) if cookie
      request = { "name" => name, "method" => method, "path" => path }
      request["headers"] = headers unless headers.empty?
      request["body"] = body if body
      cases << request
    end
    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    ar, en = RustSeed.signed_in(:ar), RustSeed.signed_in(:en, csrf: false)
    fresh, billing, zero = signed_in(:new), signed_in(:en), signed_in(:zero)

    # GET /credits: billing off for the user (Rails' 404), then on.
    add.("credits-off-ar", "/credits", cookie: ar, headers: page)
    add.("credits-off-en", "/credits", cookie: "locale=en; #{en}", headers: page)
    add.("credits-off-head", "/credits", cookie: ar, method: "HEAD")
    add.("credits-first-visit", "/credits", cookie: fresh, headers: page) # grants the signup bonus
    add.("credits-second-visit", "/credits", cookie: "#{fresh}; locale=ar", headers: page)
    add.("credits-en", "/credits", cookie: "locale=en; #{billing}", headers: page)
    add.("credits-en-no-locale-cookie", "/credits", cookie: billing, headers: page)
    add.("credits-zero", "/credits", cookie: "#{zero}; locale=ar", headers: page)
    add.("credits-head", "/credits", cookie: "#{zero}; locale=ar", method: "HEAD")
    add.("credits-no-csrf-token", "/credits", cookie: "locale=en; #{RustSeed.session_cookie(
      'session_id' => Digest::MD5.hexdigest('rust-billing-no-csrf'),
      'warden.user.user.key' => [ [ USERS[:en][:id] ], RustSeed::PASSWORDS[:en][0, 29] ]
    )}", headers: page)
    # Rails keeps these.
    add.("credits-signed-out", "/credits", headers: page)
    # Rails finds nobody signed in without a session_id, and redirects to the login page.
    add.("credits-no-session-id", "/credits", cookie: "locale=en; #{RustSeed.session_cookie(
      'warden.user.user.key' => [ [ USERS[:en][:id] ], RustSeed::PASSWORDS[:en][0, 29] ]
    )}", headers: page)
    add.("credits-locale-param", "/credits?locale=ar", cookie: signed_in(:switch), headers: page) # saves the locale
    add.("credits-flash", "/credits",
         cookie: "locale=en; #{signed_in(:en, 'flash' => { 'discard' => [], 'flashes' => { 'notice' => 'Paid' } })}",
         headers: page)
    # No JSON case: Rails' MissingExactTemplate (406) goes to PostHog's exception capture, whose
    # background send lands in a random later case's effects.
    add.("credits-query", "/credits?page=2", cookie: "locale=en; #{billing}", headers: page)
    RustSeed::BROWSERS.each do |name, agent|
      add.("credits-#{name}", "/credits", cookie: "locale=en; #{billing}", headers: page.merge("User-Agent" => agent))
    end

    # The résumé edit page's credit chip for billing testers.
    edit = ->(key) { "/resumes/#{RESUMES.fetch(key)}/edit" }
    add.("credits-resume-edit-en", edit.(:en), cookie: "locale=en; #{billing}", headers: page)
    add.("credits-resume-edit-zero", edit.(:zero), cookie: "#{zero}; locale=ar", headers: page)
    # Rails' 404 before the header: no bonus yet.
    add.("credits-resume-edit-not-mine", edit.(:en), cookie: "locale=en; #{signed_in(:edit)}", headers: page)
    add.("credits-resume-edit-first", edit.(:edit), cookie: "locale=en; #{signed_in(:edit)}", headers: page) # grants the bonus
    add.("credits-resume-edit-again", edit.(:edit), cookie: "locale=en; #{signed_in(:edit)}", headers: page)

    callback_cases(add)
    buy_cases(add)
    cases
  end

  # A masked token of signed_in(key)'s session, as the page prints it: the global one, or a
  # form's for its action and method. A fixed pad, so the inputs file stays put.
  def token(key, action: nil, method: nil)
    real = Digest::SHA256.digest("rust-billing-#{key}")
    raw = OpenSSL::HMAC.digest("SHA256", real, action ? "#{action}##{method}" : "!real_csrf_token")
    pad = Digest::SHA256.digest("rust-billing-pad-#{key}")
    Base64.urlsafe_encode64(pad + pad.bytes.zip(raw.bytes).map { |a, b| (a ^ b).chr }.join, padding: false)
  end

  # POST /profile/redeem_coupon, POST /credits/purchase and GET /credits/complete
  # (units/buy, rust/README.md, Buying). Coupons from rust/fixtures/coupons.yml; Moyasar's new
  # invoice is rust/fixtures/moyasar/created.json for every purchase, so the second one collides
  # with the first's invoice id (Rails' 500 after marking it failed).
  def buy_cases(add)
    form = { "Content-Type" => "application/x-www-form-urlencoded",
             "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    post = lambda do |name, path, key, fields, cookie: nil, headers: {}, per_form: true, csrf: nil|
      csrf ||= per_form ? token(key, action: path, method: "post") : token(key)
      body = URI.encode_www_form({ "authenticity_token" => csrf }.merge(fields).compact)
      add.(name, path, method: "POST", cookie: cookie || signed_in(key), headers: form.merge(headers), body: body)
    end
    redeem = ->(name, key, fields, **opts) { post.(name, "/profile/redeem_coupon", key, fields, **opts) }
    en = ->(key) { "locale=en; #{signed_in(key)}" }

    redeem.("coupon-01-blank", :coupon, { "code" => "  " })
    redeem.("coupon-02-no-code", :coupon, {}, per_form: false)
    redeem.("coupon-03-unknown", :coupon, { "code" => "NOPE-123" })
    redeem.("coupon-04-inactive", :coupon, { "code" => "RUST-OFF" })
    redeem.("coupon-05-expired", :coupon, { "code" => "RUST-EXPIRED" })
    redeem.("coupon-06-not-the-owner", :coupon_ar, { "code" => "RUST-OWNER" })
    redeem.("coupon-07-gift", :coupon_ar, { "code" => " rust-gift-100\t" })
    redeem.("coupon-08-gift-again", :coupon_ar, { "code" => "RUST-GIFT-100" })
    redeem.("coupon-09-unlimited", :coupon_ar, { "code" => "RUST-UNLIMITED", "commit" => "Apply" })
    redeem.("coupon-10-owner", :coupon_en, { "code" => "rust-owner" }, cookie: en.(:coupon_en))
    redeem.("coupon-11-later", :coupon_en, { "code" => "RUST-LATER" }, cookie: en.(:coupon_en), per_form: false)
    redeem.("coupon-12-gift-en", :coupon_en, { "code" => "RUST-GIFT-100" }, cookie: en.(:coupon_en))
    # BuyState seeds the limited user's coupon counter at 5.
    redeem.("coupon-13-limited", :limit, { "code" => "RUST-GIFT-100" }, cookie: en.(:limit))
    redeem.("coupon-14-limited-referer", :limit, { "code" => "RUST-GIFT-100" }, cookie: en.(:limit),
            headers: { "X-Forwarded-Host" => "seera.test", "Referer" => "https://seera.test/profile?tab=1" })
    redeem.("coupon-15-limited-other-host", :limit, { "code" => "RUST-GIFT-100" }, cookie: en.(:limit),
            headers: { "Referer" => "https://elsewhere.test/profile" })
    # Rails keeps these.
    redeem.("coupon-16-json", :coupon, { "code" => "NOPE" }, headers: { "Accept" => "application/json" })
    redeem.("coupon-17-bad-token", :coupon, { "authenticity_token" => "x", "code" => "RUST-UNLIMITED" })
    redeem.("coupon-18-analytics", :coupon_en, { "code" => "RUST-UNLIMITED" },
            cookie: "analytics_consent=granted; #{en.(:coupon_en)}")
    redeem.("coupon-19-list", :coupon, { "code[]" => "RUST-GIFT-100" })
    redeem.("coupon-20-flash", :coupon, { "code" => "NOPE" },
            cookie: signed_in(:coupon, "flash" => { "discard" => [], "flashes" => { "notice" => "Hi" } }))
    redeem.("coupon-21-signed-out", :coupon, { "code" => "NOPE" }, cookie: "locale=ar")
    redeem.("coupon-22-odd-referer", :coupon, { "code" => "NOPE" }, headers: { "Referer" => "/profile#x" })
    # Each reads what the other wrote: Rust finds coupon-18's redemption (Rails'), Rails coupon-07's
    # (Rust's, through the analytics cookie Rust leaves to Rails).
    redeem.("coupon-23-after-rails", :coupon_en, { "code" => "RUST-UNLIMITED" }, cookie: en.(:coupon_en))
    redeem.("coupon-24-after-rust", :coupon_ar, { "code" => "RUST-GIFT-100" },
            cookie: "analytics_consent=granted; #{signed_in(:coupon_ar)}")

    buy = ->(name, key, fields, **opts) { post.(name, "/credits/purchase", key, fields, **opts) }
    buy.("credits-purchase-01-unknown-pack", :en, { "pack" => "credits_999" }, cookie: en.(:en))
    buy.("credits-purchase-02-new", :en, { "pack" => "credits_100" }, cookie: en.(:en))
    buy.("credits-purchase-03-same-invoice", :en, { "pack" => "credits_300" }, cookie: en.(:en), per_form: false)
    buy.("credits-purchase-04-no-pack", :zero, {})
    # Six in a row (well within the limit's minute): the sixth is over it.
    ("a".."f").each do |n|
      buy.("credits-purchase-05#{n}-limit", :limit, { "pack" => "credits_999" }, cookie: en.(:limit))
    end
    buy.("credits-purchase-06-billing-off", :ar, { "pack" => "credits_100" }, cookie: RustSeed.signed_in(:ar),
         csrf: RustSeed.token(:ar, action: "/credits/purchase", method: "post"))
    # Rails keeps the bad token and JSON; a list is an unknown pack to both.
    buy.("credits-purchase-07-bad-token", :zero, { "authenticity_token" => "x", "pack" => "credits_100" })
    buy.("credits-purchase-08-list", :zero, { "pack[]" => "credits_100" })
    buy.("credits-purchase-09-json", :zero, { "pack" => "credits_999" }, headers: { "Accept" => "application/json" })

    page = { "Accept" => "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8" }
    complete = lambda do |name, id, key: :en, cookie: nil, method: "GET", query: nil|
      add.(name, "/credits/complete?#{query || "purchase_id=#{id}"}", method: method,
           cookie: cookie || en.(key), headers: page)
    end
    ids = PURCHASES.transform_values { |v| v[:id] }
    complete.("credits-settle-01-paid", ids[:done])
    complete.("credits-settle-02-no-invoice", ids[:no_invoice])
    complete.("credits-settle-03-initiated", ids[:initiated])
    complete.("credits-settle-04-expired", ids[:expired])
    complete.("credits-settle-05-amount", ids[:amount])
    complete.("credits-settle-06-moyasar-down", ids[:down])
    complete.("credits-settle-07-currency", ids[:currency])
    complete.("credits-settle-08-other-id", ids[:other_id])
    complete.("credits-settle-09-failed-other", ids[:failed_other])
    complete.("credits-settle-10-new", NEXT_PURCHASE_ID) # credits-purchase-02's: paid, granted
    complete.("credits-settle-11-new-again", NEXT_PURCHASE_ID)
    complete.("credits-settle-12-collided", NEXT_PURCHASE_ID + 1) # failed, no invoice id saved
    complete.("credits-settle-13-head", ids[:initiated], method: "HEAD")
    complete.("credits-settle-14-numeric", ids[:numeric])
    complete.("credits-settle-15-analytics", ids[:done], cookie: "analytics_consent=granted; #{en.(:en)}")
    complete.("credits-settle-16-not-mine", ids[:initiated], cookie: signed_in(:zero))
    complete.("credits-settle-17-missing", 3_000_019_999)
    complete.("credits-settle-18-billing-off", ids[:initiated], cookie: RustSeed.signed_in(:ar))
    # Rails keeps these: a locale cookie that is not the user's, ids `find` casts its own way.
    complete.("credits-settle-19-other-locale", ids[:done], cookie: "locale=ar; #{signed_in(:en)}")
    complete.("credits-settle-20-word-id", nil, query: "purchase_id=abc")
    complete.("credits-settle-21-no-id", nil, query: "x=1")
  end

  # Moyasar's callback (Rails answers; Rust checks it in shadow, units/moyasar_callback.rs): each
  # purchase's invoice gets its rust/fixtures/moyasar/ answer from the HTTP effect sink.
  def callback_cases(add)
    path = "/credits/moyasar/callback"
    json = { "Content-Type" => "application/json", "Accept" => "*/*", "User-Agent" => "Moyasar" }
    post = ->(name, body, headers: json, query: "") { add.(name, "#{path}#{query}", method: "POST", headers: headers, body: body) }
    post.("callback-paid", '{"id":"inv_rust_paid","status":"paid"}')
    post.("callback-paid-again", '{"id":"inv_rust_paid","status":"paid"}')
    post.("callback-expired", '{"id":"inv_rust_expired","status":"expired"}')
    post.("callback-expired-again", "", headers: json.except("Content-Type"), query: "?id=inv_rust_expired")
    post.("callback-amount", '{"id":"inv_rust_amount"}')
    post.("callback-initiated", '{"id":"inv_rust_initiated"}')
    post.("callback-done", '{"id":"inv_rust_done"}')
    post.("callback-down", '{"id":"inv_rust_down"}')
    post.("callback-currency", '{"id":"inv_rust_currency"}')
    post.("callback-other-id", '{"id":"inv_rust_other_id"}')
    post.("callback-failed-other", '{"id":"inv_rust_failed_other"}')
    post.("callback-lower", '{"id":"inv_rust_lower"}')
    post.("callback-webhook-numeric", '{"type":"payment_paid","data":{"invoice_id":4242,"id":"pay_rust_1"}}')
    post.("callback-form", "id=inv_rust_big&status=paid",
          headers: json.merge("Content-Type" => "application/x-www-form-urlencoded"))
    post.("callback-no-invoice-id", '{"id":""}')
    post.("callback-unknown", '{"id":"inv_nobody"}')
    post.("callback-array", '{"id":["inv_rust_initiated"],"data":"x"}')
    post.("callback-empty", "{}")
    add.("callback-get", path, headers: { "Accept" => "*/*" })
  end
end
