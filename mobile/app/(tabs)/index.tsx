import { router, useFocusEffect } from 'expo-router';
import { useCallback, useState } from 'react';
import { Pressable, RefreshControl, View } from 'react-native';
import { resumes as fetchResumes, type Resume } from '../../src/api';
import { lang, t } from '../../src/i18n';
import { useSession } from '../../src/session';
import { gold, green, useTheme } from '../../src/theme';
import { Circ, Glass, Screen, styles, T } from '../../src/ui';

const date = (iso: string) => new Date(iso).toLocaleDateString(lang, { day: 'numeric', month: 'short', year: 'numeric' });

export default function MyCvs() {
  const th = useTheme();
  const { me } = useSession();
  const [list, setList] = useState<Resume[] | null>(null);
  const [error, setError] = useState(false);
  const [refreshing, setRefreshing] = useState(false);

  const load = useCallback(async () => {
    try {
      setList(await fetchResumes());
      setError(false);
    } catch {
      setError(true);
    }
  }, []);

  useFocusEffect(
    useCallback(() => {
      load();
    }, [load]),
  );

  const refresh = async () => {
    setRefreshing(true);
    await load();
    setRefreshing(false);
  };

  return (
    <Screen
      title={t('myCvs')}
      refresh={<RefreshControl refreshing={refreshing} onRefresh={refresh} tintColor={green} />}
      right={
        <>
          {me?.credits != null ? (
            <Glass style={[styles.row, { height: 38, borderRadius: 19, paddingHorizontal: 12, gap: 6 }]}>
              <View style={{ width: 18, height: 18, borderRadius: 9, backgroundColor: gold }} />
              <T w={600} size={15} style={{ fontVariant: ['tabular-nums'] }}>
                {me.credits}
              </T>
            </Glass>
          ) : (
            <View />
          )}
          <Circ tint icon="plus" label={t('jobCv')} onPress={() => router.push('/job-cv')} />
        </>
      }
    >
      {error && (
        <T size={15} color={th.err} style={{ paddingHorizontal: 8 }}>
          {t('error')}
        </T>
      )}
      {list?.length === 0 && (
        <T size={16} color={th.ink2} style={{ paddingHorizontal: 8 }}>
          {t('noCvs')}
        </T>
      )}
      <View style={{ gap: 10 }}>
        {list?.map((cv) => {
          const name = cv.complete_name?.trim() || t('yourCv');
          return (
            <Pressable key={cv.id} onPress={() => router.push({ pathname: '/preview', params: { path: cv.pdf_url, name } })}>
              <Glass style={[styles.row, { gap: 14, padding: 12, borderRadius: 26 }]}>
                <Paper />
                <View style={{ flex: 1 }}>
                  <T w={600} size={16} numberOfLines={1}>
                    {name}
                  </T>
                  <T size={13} color={th.ink3} style={{ marginTop: 3 }}>
                    {date(cv.updated_at)}
                  </T>
                </View>
              </Glass>
            </Pressable>
          );
        })}
      </View>
    </Screen>
  );
}

// A small page sketch, like the mockup thumbnails.
function Paper() {
  return (
    <View style={{ width: 46, height: 62, borderRadius: 5, backgroundColor: '#fff', padding: 6, gap: 4, direction: 'ltr' }}>
      <View style={{ height: 4, width: '70%', borderRadius: 2, backgroundColor: '#0a1410' }} />
      <View style={{ height: 3, width: '45%', borderRadius: 2, backgroundColor: green }} />
      {[90, 80, 86, 70, 84].map((w) => (
        <View key={w} style={{ height: 2.5, width: `${w}%`, borderRadius: 2, backgroundColor: '#e3e8e5' }} />
      ))}
    </View>
  );
}
