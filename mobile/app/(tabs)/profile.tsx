import { useFocusEffect } from 'expo-router';
import * as Sharing from 'expo-sharing';
import { useCallback, useState } from 'react';
import { ActivityIndicator, Alert, Pressable, StyleSheet, View } from 'react-native';
import { deleteAccount, exportData, me as fetchMe, signOut } from '../../src/api';
import { t } from '../../src/i18n';
import { useSession } from '../../src/session';
import { gold, green, green2, useTheme } from '../../src/theme';
import { Glass, Icon, Screen, styles, T, type IconName } from '../../src/ui';

export default function Profile() {
  const th = useTheme();
  const { me, setMe } = useSession();
  const [busy, setBusy] = useState<'export' | 'delete' | 'out' | null>(null);
  const [error, setError] = useState(false);

  // Credits change as the user spends them elsewhere.
  useFocusEffect(
    useCallback(() => {
      fetchMe().then((m) => m && setMe(m), () => {});
    }, [setMe]),
  );

  const act = async (kind: 'export' | 'delete' | 'out', work: () => Promise<void>) => {
    setBusy(kind);
    setError(false);
    try {
      await work();
    } catch {
      setError(true);
    } finally {
      setBusy(null);
    }
  };

  const onExport = () =>
    act('export', async () => {
      await Sharing.shareAsync(await exportData(), { mimeType: 'application/json', UTI: 'public.json' });
    });

  const onDelete = () =>
    Alert.alert(t('deleteConfirm'), undefined, [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('delete'),
        style: 'destructive',
        onPress: () =>
          act('delete', async () => {
            await deleteAccount();
            setMe(null);
          }),
      },
    ]);

  const onSignOut = () =>
    act('out', async () => {
      await signOut();
      setMe(null);
    });

  const email = me?.email ?? '';

  return (
    <Screen title={t('profile')}>
      <Glass style={[styles.row, { gap: 14, padding: 16, borderRadius: 30 }]}>
        <View style={[styles.center, { width: 56, height: 56, borderRadius: 28, backgroundColor: green }]}>
          <T w={700} size={22} color="#fff">
            {email.charAt(0).toUpperCase()}
          </T>
        </View>
        <T w={600} size={16} style={{ flex: 1, writingDirection: 'ltr' }} numberOfLines={1}>
          {email}
        </T>
        {me?.credits != null && (
          <View style={[styles.row, { gap: 6, height: 38, paddingHorizontal: 12, borderRadius: 19, backgroundColor: th.fill }]} accessibilityLabel={`${t('credits')} ${me.credits}`}>
            <View style={{ width: 18, height: 18, borderRadius: 9, backgroundColor: gold }} />
            <T w={600} size={15} style={{ fontVariant: ['tabular-nums'] }}>
              {me.credits}
            </T>
          </View>
        )}
      </Glass>

      <Glass style={{ borderRadius: 26, marginTop: 28 }}>
        <Row icon="down" bg={green2} label={t('export')} busy={busy === 'export'} onPress={onExport} />
        <View style={{ height: StyleSheet.hairlineWidth, backgroundColor: th.line, marginStart: 60 }} />
        <Row icon="trash" bg={th.err} color={th.err} label={t('delete')} busy={busy === 'delete'} onPress={onDelete} />
      </Glass>

      {error && (
        <T w={500} size={15} color={th.err} style={{ marginTop: 16, paddingHorizontal: 8 }}>
          {t('error')}
        </T>
      )}

      <Pressable onPress={onSignOut} disabled={busy !== null} accessibilityRole="button" style={{ alignItems: 'center', paddingVertical: 22 }}>
        {busy === 'out' ? (
          <ActivityIndicator color={th.err} />
        ) : (
          <T w={600} size={16} color={th.err}>
            {t('signOut')}
          </T>
        )}
      </Pressable>
    </Screen>
  );
}

function Row({
  icon,
  bg,
  color,
  label,
  busy,
  onPress,
}: {
  icon: IconName;
  bg: string;
  color?: string;
  label: string;
  busy: boolean;
  onPress: () => void;
}) {
  const th = useTheme();
  return (
    <Pressable onPress={onPress} disabled={busy} accessibilityRole="button" style={[styles.row, { gap: 12, minHeight: 56, paddingHorizontal: 16 }]}>
      <View style={[styles.center, { width: 32, height: 32, borderRadius: 10, backgroundColor: bg }]}>
        <Icon name={icon} size={19} color="#fff" />
      </View>
      <T size={16.5} color={color ?? th.ink} style={{ flex: 1 }}>
        {label}
      </T>
      {busy && <ActivityIndicator color={th.ink3} />}
    </Pressable>
  );
}
