import { useState } from 'react';
import { KeyboardAvoidingView, Linking, ScrollView, Switch, TextInput, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { base, me, sendCode, verifyCode } from '../src/api';
import { t } from '../src/i18n';
import { useSession } from '../src/session';
import { font, green, useTheme } from '../src/theme';
import { Button, Circ, Field, Glass, Huge, Logo, styles, T } from '../src/ui';

const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

export default function SignIn() {
  const th = useTheme();
  const insets = useSafeAreaInsets();
  const { setMe } = useSession();
  const [step, setStep] = useState<'email' | 'code'>('email');
  const [email, setEmail] = useState('');
  const [consent, setConsent] = useState(false);
  const [code, setCode] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await work();
    } catch {
      setError(t('error'));
    } finally {
      setBusy(false);
    }
  };

  const onContinue = () =>
    run(async () => {
      if (await sendCode(email.trim())) {
        setCode('');
        setStep('code');
      } else setError(t('codeFailed'));
    });

  const onVerify = (value = code) =>
    run(async () => {
      if (!(await verifyCode(email.trim(), value))) {
        setError(t('wrongCode'));
        return;
      }
      const user = await me();
      if (user) setMe(user);
      else setError(t('error'));
    });

  const back = () => {
    setStep('email');
    setError(null);
  };

  const link = (label: string, path: string) => (
    <T w={600} size={14} color={th.mtext} onPress={() => Linking.openURL(base + path)} accessibilityRole="link">
      {label}
    </T>
  );

  return (
    <KeyboardAvoidingView behavior="padding" style={{ flex: 1, backgroundColor: th.bg }}>
      <ScrollView
        contentContainerStyle={{ flexGrow: 1, paddingTop: insets.top + 8, paddingBottom: insets.bottom + 16, paddingHorizontal: 22 }}
        keyboardShouldPersistTaps="handled"
      >
        {step === 'email' ? (
          <View style={[styles.row, { gap: 10, height: 56 }]}>
            <Logo />
            <T w={700} size={20}>
              {t('seera')}
            </T>
          </View>
        ) : (
          <View style={[styles.row, { height: 56 }]}>
            <Circ icon="back" label={t('changeEmail')} onPress={back} />
          </View>
        )}

        <Huge style={{ marginTop: 28 }}>{step === 'email' ? t('signIn') : t('enterCode')}</Huge>

        {step === 'email' ? (
          <View style={{ gap: 14, marginTop: 28 }}>
            <Field
              label={t('email')}
              value={email}
              onChangeText={setEmail}
              keyboardType="email-address"
              autoCapitalize="none"
              autoCorrect={false}
              autoComplete="email"
              textContentType="emailAddress"
              returnKeyType="next"
            />
            <View style={[styles.row, { gap: 12, paddingHorizontal: 4 }]}>
              <Switch value={consent} onValueChange={setConsent} trackColor={{ true: green }} />
              <T size={14} color={th.ink2} style={{ flex: 1 }}>
                {t('agree')} {link(t('privacy'), '/privacy')} {t('and')} {link(t('terms'), '/terms')}
              </T>
            </View>
          </View>
        ) : (
          <View style={{ gap: 14, marginTop: 14 }}>
            <View style={[styles.row, { justifyContent: 'space-between', gap: 10 }]}>
              <T w={600} size={16} style={{ flexShrink: 1, writingDirection: 'ltr' }} numberOfLines={1}>
                {email.trim()}
              </T>
              <T w={600} size={15} color={th.mtext} onPress={back}>
                {t('changeEmail')}
              </T>
            </View>
            <Glass style={{ borderRadius: 20, height: 72, justifyContent: 'center', marginTop: 10 }}>
              <TextInput
                value={code}
                onChangeText={(v) => {
                  const digits = v.replace(/\D/g, '').slice(0, 6);
                  setCode(digits);
                  if (digits.length === 6 && !busy) onVerify(digits);
                }}
                keyboardType="number-pad"
                textContentType="oneTimeCode"
                autoComplete="one-time-code"
                autoFocus
                maxLength={6}
                accessibilityLabel={t('code')}
                selectionColor={green}
                style={[{ color: th.ink, fontSize: 32, letterSpacing: 14, textAlign: 'center', writingDirection: 'ltr' }, font(500)]}
              />
            </Glass>
          </View>
        )}

        {error ? (
          <T w={500} size={15} color={th.err} style={{ marginTop: 16, paddingHorizontal: 4 }}>
            {error}
          </T>
        ) : null}

        <View style={{ flex: 1, minHeight: 24 }} />

        {step === 'email' ? (
          <Button tint label={t('continue')} busy={busy} disabled={!consent || !EMAIL.test(email.trim())} onPress={onContinue} />
        ) : (
          <Button tint label={t('verify')} busy={busy} disabled={code.length !== 6} onPress={() => onVerify()} />
        )}
      </ScrollView>
    </KeyboardAvoidingView>
  );
}
