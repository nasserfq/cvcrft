import { router, useLocalSearchParams } from 'expo-router';
import * as Sharing from 'expo-sharing';
import { useEffect, useState } from 'react';
import { ActivityIndicator, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { WebView } from 'react-native-webview';
import { download } from '../src/api';
import { t } from '../src/i18n';
import { green, useTheme } from '../src/theme';
import { Button, Circ, Glass, styles, T } from '../src/ui';

export default function Preview() {
  const th = useTheme();
  const insets = useSafeAreaInsets();
  const { path, name } = useLocalSearchParams<{ path: string; name: string }>();
  const [uri, setUri] = useState<string | null>(null);
  const [error, setError] = useState(false);

  const load = () => {
    setError(false);
    download(path, `${name || 'CV'}.pdf`).then(setUri, () => setError(true));
  };
  useEffect(load, [path, name]);

  const share = () => uri && Sharing.shareAsync(uri, { mimeType: 'application/pdf', UTI: 'com.adobe.pdf' });

  return (
    <View style={{ flex: 1, backgroundColor: th.bg, paddingTop: insets.top }}>
      <View style={[styles.nav, { paddingHorizontal: 16 }]}>
        <Circ icon="back" onPress={() => router.back()} />
        <Glass style={{ height: 44, borderRadius: 22, paddingHorizontal: 18, justifyContent: 'center', flexShrink: 1 }}>
          <T w={600} size={15} numberOfLines={1}>
            {name}
          </T>
        </Glass>
        <Circ icon="share" label={t('share')} onPress={share} />
      </View>
      <View style={{ flex: 1, margin: 12, marginBottom: insets.bottom + 12, borderRadius: 16, overflow: 'hidden', backgroundColor: th.stage }}>
        {uri ? (
          <WebView source={{ uri }} originWhitelist={['*']} allowingReadAccessToURL={uri} style={{ backgroundColor: th.stage }} />
        ) : error ? (
          <View style={[styles.center, { flex: 1, gap: 16 }]}>
            <T w={600}>{t('error')}</T>
            <Button label={t('retry')} onPress={load} />
          </View>
        ) : (
          <ActivityIndicator style={{ flex: 1 }} color={green} />
        )}
      </View>
    </View>
  );
}
