import {
  BricolageGrotesque_400Regular,
  BricolageGrotesque_500Medium,
  BricolageGrotesque_600SemiBold,
  BricolageGrotesque_700Bold,
  BricolageGrotesque_800ExtraBold,
} from '@expo-google-fonts/bricolage-grotesque';
import { ReadexPro_400Regular, ReadexPro_500Medium, ReadexPro_600SemiBold, ReadexPro_700Bold } from '@expo-google-fonts/readex-pro';
import { useFonts } from 'expo-font';
import { Stack } from 'expo-router';
import { StatusBar } from 'expo-status-bar';
import { useCallback, useEffect, useState } from 'react';
import { View } from 'react-native';
import { ApiError, me as fetchMe, refreshCsrf, type Me } from '../src/api';
import { t } from '../src/i18n';
import { Session } from '../src/session';
import { setFontsLoaded, useTheme } from '../src/theme';
import { Button, Logo, T } from '../src/ui';

type Boot = 'loading' | 'ready' | 'update' | 'offline';

export default function Root() {
  const th = useTheme();
  const [fontsLoaded, fontError] = useFonts({
    BricolageGrotesque_400Regular,
    BricolageGrotesque_500Medium,
    BricolageGrotesque_600SemiBold,
    BricolageGrotesque_700Bold,
    BricolageGrotesque_800ExtraBold,
    ReadexPro_400Regular,
    ReadexPro_500Medium,
    ReadexPro_600SemiBold,
    ReadexPro_700Bold,
  });
  const [boot, setBoot] = useState<Boot>('loading');
  const [me, setMe] = useState<Me | null>(null);

  const start = useCallback(async () => {
    setBoot('loading');
    try {
      await refreshCsrf();
      setMe(await fetchMe());
      setBoot('ready');
    } catch (e) {
      setBoot(e instanceof ApiError && e.status === 404 ? 'update' : 'offline');
    }
  }, []);

  useEffect(() => {
    start();
  }, [start]);

  setFontsLoaded(fontsLoaded);
  if (!fontsLoaded && !fontError) return null;

  if (boot !== 'ready') {
    return (
      <View style={{ flex: 1, backgroundColor: th.bg, alignItems: 'center', justifyContent: 'center', gap: 20, padding: 24 }}>
        <StatusBar style="auto" />
        <Logo size={56} />
        {boot !== 'loading' && (
          <>
            <T w={600} size={17} style={{ textAlign: 'center' }}>
              {boot === 'update' ? t('updateServer') : t('error')}
            </T>
            <Button label={t('retry')} onPress={start} />
          </>
        )}
      </View>
    );
  }

  return (
    <Session.Provider value={{ me, setMe }}>
      <StatusBar style="auto" />
      <Stack screenOptions={{ headerShown: false, contentStyle: { backgroundColor: th.bg } }}>
        <Stack.Protected guard={!!me}>
          <Stack.Screen name="(tabs)" />
          <Stack.Screen name="preview" />
          <Stack.Screen name="job-cv" options={{ presentation: 'modal' }} />
        </Stack.Protected>
        <Stack.Protected guard={!me}>
          <Stack.Screen name="sign-in" />
        </Stack.Protected>
      </Stack>
    </Session.Provider>
  );
}
