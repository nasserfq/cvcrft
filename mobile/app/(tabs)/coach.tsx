import { useEffect, useRef, useState } from 'react';
import { ActivityIndicator, KeyboardAvoidingView, ScrollView, TextInput, View, type ScrollViewInstance } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { ApiError, sendMessage, startChat } from '../../src/api';
import { openChat, type Chat } from '../../src/cable';
import { t } from '../../src/i18n';
import type { Frame } from '../../src/parse';
import { font, green, useTheme } from '../../src/theme';
import { Circ, Glass, Logo, styles, T, TAB_SPACE, useKeyboardShown } from '../../src/ui';

type Msg = { me: boolean; text: string; error?: boolean };

// One chat per app session, kept in memory only.
export default function Coach() {
  const th = useTheme();
  const insets = useSafeAreaInsets();
  const keyboard = useKeyboardShown();
  const [msgs, setMsgs] = useState<Msg[]>([]);
  const [draft, setDraft] = useState('');
  const [busy, setBusy] = useState(false);
  const chatId = useRef<number | null>(null);
  const conn = useRef<Chat | null>(null);
  const waiting = useRef(false);
  const scroll = useRef<ScrollViewInstance>(null);

  useEffect(() => () => conn.current?.close(), []);

  const setReply = (text: string, error = false) =>
    setMsgs((m) => [...m.slice(0, -1), { me: false, text, error }]);

  const finish = () => {
    waiting.current = false;
    setBusy(false);
  };

  const onFrame = (f: Frame) => {
    if (!waiting.current) return;
    if (f.kind === 'chunk') setReply(f.text);
    else if (f.kind === 'done') {
      if (f.text) setReply(f.text);
      finish();
    } else {
      setReply(t('error'), true);
      finish();
    }
  };

  const send = async () => {
    const content = draft.trim();
    if (!content || busy) return;
    setDraft('');
    setBusy(true);
    waiting.current = true;
    setMsgs((m) => [...m, { me: true, text: content }, { me: false, text: '' }]);
    try {
      chatId.current ??= await startChat();
      if (!conn.current?.isOpen()) conn.current = await openChat(chatId.current, onFrame);
      await sendMessage(chatId.current, content);
    } catch (e) {
      setReply(e instanceof ApiError && e.serverMessage ? e.serverMessage : t('error'), true);
      finish();
    }
  };

  return (
    <KeyboardAvoidingView behavior="padding" style={{ flex: 1, backgroundColor: th.bg }}>
      <View style={[styles.nav, { paddingTop: insets.top, height: insets.top + 64, paddingHorizontal: 16 }]}>
        <Glass style={[styles.row, { gap: 10, height: 52, borderRadius: 26, paddingStart: 6, paddingEnd: 18 }]}>
          <Logo size={40} />
          <T w={700} size={16}>
            {t('coach')}
          </T>
        </Glass>
      </View>
      <ScrollView
        ref={scroll}
        style={{ flex: 1 }}
        contentContainerStyle={{ padding: 14, gap: 10 }}
        keyboardDismissMode="interactive"
        onContentSizeChange={() => scroll.current?.scrollToEnd({ animated: true })}
      >
        {msgs.map((m, i) =>
          m.me ? (
            <Glass key={i} tint style={[bubble, { alignSelf: 'flex-end', borderBottomEndRadius: 8 }]}>
              <T size={15.5} color="#fff" style={{ lineHeight: 22 }}>
                {m.text}
              </T>
            </Glass>
          ) : (
            <Glass key={i} style={[bubble, { alignSelf: 'flex-start', borderBottomStartRadius: 8 }]}>
              {m.text ? (
                <T size={15.5} color={m.error ? th.err : th.ink} style={{ lineHeight: 22 }}>
                  {m.text}
                </T>
              ) : (
                <ActivityIndicator color={th.ink3} />
              )}
            </Glass>
          ),
        )}
      </ScrollView>
      <View style={[styles.row, { gap: 8, paddingHorizontal: 12, paddingTop: 8, paddingBottom: keyboard ? 8 : insets.bottom + TAB_SPACE - 20 }]}>
        <Glass style={[styles.row, { flex: 1, minHeight: 50, borderRadius: 25, paddingStart: 18, paddingEnd: 3, gap: 8 }]}>
          <TextInput
            value={draft}
            onChangeText={setDraft}
            placeholder={t('message')}
            placeholderTextColor={th.ink3}
            selectionColor={green}
            multiline
            style={[{ flex: 1, color: th.ink, fontSize: 16, paddingVertical: 12, maxHeight: 120, textAlign: 'auto' }, font(400)]}
          />
          <Circ tint icon="send" label={t('message')} onPress={send} />
        </Glass>
      </View>
    </KeyboardAvoidingView>
  );
}

const bubble = { maxWidth: '84%', paddingHorizontal: 16, paddingVertical: 12, borderRadius: 24 } as const;
