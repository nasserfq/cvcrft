import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cableFrame, cableType, chatIdFromUrl, csrfFromHtml, signedIn } from './parse.ts';

test('csrfFromHtml', () => {
  assert.equal(
    csrfFromHtml('<meta name="csrf-param" content="authenticity_token" />\n<meta name="csrf-token" content="abc+/=" />'),
    'abc+/=',
  );
  assert.equal(csrfFromHtml(`<meta content='xyz' name='csrf-token'>`), 'xyz');
  assert.equal(csrfFromHtml('<html><head><title>x</title></head></html>'), null);
  assert.equal(csrfFromHtml('<meta name="csrf-param" content="authenticity_token">'), null);
});

test('signedIn', () => {
  assert.equal(signedIn('https://cvcrft.com/auth/status', { authenticated: true }), true);
  assert.equal(signedIn('https://cvcrft.com/auth/status', { authenticated: false }), false);
  assert.equal(signedIn('https://cvcrft.com/login?otp_sent=true&email=a%40b.c&return_to=%2Fauth%2Fstatus', { authenticated: true }), false);
  assert.equal(signedIn('https://cvcrft.com/auth/status', null), false);
});

test('chatIdFromUrl', () => {
  assert.equal(chatIdFromUrl('https://cvcrft.com/coach/chats/42'), 42);
  assert.equal(chatIdFromUrl('http://localhost:3000/coach/chats/7?x=1'), 7);
  assert.equal(chatIdFromUrl('https://cvcrft.com/coach/chats'), null);
  assert.equal(chatIdFromUrl('https://cvcrft.com/login'), null);
});

test('cableFrame', () => {
  const id = JSON.stringify({ channel: 'Coach::ChatChannel', chat_id: 1 });
  assert.equal(cableFrame('{"type":"welcome"}'), null);
  assert.equal(cableFrame('{"type":"ping","message":1700000000}'), null);
  assert.equal(cableFrame(JSON.stringify({ identifier: id, type: 'confirm_subscription' })), null);
  assert.deepEqual(cableFrame(JSON.stringify({ identifier: id, type: 'reject_subscription' })), { kind: 'error' });
  assert.deepEqual(cableFrame(JSON.stringify({ identifier: id, message: { type: 'chunk', text: 'Hi' } })), { kind: 'chunk', text: 'Hi' });
  assert.deepEqual(cableFrame(JSON.stringify({ identifier: id, message: { type: 'done', text: 'Hi there' } })), { kind: 'done', text: 'Hi there' });
  assert.deepEqual(cableFrame(JSON.stringify({ identifier: id, message: { type: 'error' } })), { kind: 'error' });
  assert.equal(cableFrame(JSON.stringify({ identifier: id, message: { type: 'draft', draft: {} } })), null);
  assert.equal(cableFrame('not json'), null);
});

test('cableType', () => {
  assert.equal(cableType('{"type":"welcome"}'), 'welcome');
  assert.equal(cableType('{"identifier":"{}","type":"confirm_subscription"}'), 'confirm_subscription');
  assert.equal(cableType('{"identifier":"{}","message":{"type":"chunk"}}'), null);
  assert.equal(cableType('null'), null);
  assert.equal(cableType('oops'), null);
});
