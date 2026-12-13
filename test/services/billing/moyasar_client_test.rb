require "test_helper"

class Billing::MoyasarClientTest < ActiveSupport::TestCase
  def ok(body)
    Net::HTTPOK.new("1.1", "200", "OK").tap { |res| res.stubs(:body).returns(body) }
  end

  test "reads invoices from Moyasar over TLS by default" do
    Net::HTTP.expects(:start).with { |host, port, opts| host == "api.moyasar.com" && port == 443 && opts[:use_ssl] }
             .returns(ok('{"id":"inv_1","status":"paid"}'))

    assert_equal "paid", Billing::MoyasarClient.new(secret_key: "sk_test").fetch_invoice("inv_1")["status"]
  end

  test "MOYASAR_API_URL points it at another server" do
    Net::HTTP.expects(:start).with { |host, port, opts| host == "127.0.0.1" && port == 9 && !opts[:use_ssl] }
             .returns(ok('{"id":"inv_1"}'))

    client = Billing::MoyasarClient.new(secret_key: "sk_test", base_url: "http://127.0.0.1:9/v1")
    assert_equal "inv_1", client.fetch_invoice("inv_1")["id"]
  end
end
