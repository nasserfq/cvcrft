import { router } from 'expo-router';
import { useEffect, useRef, useState } from 'react';
import { Pressable, ScrollView, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { ApiError, generate, generation, resumes, type Resume } from '../src/api';
import { t } from '../src/i18n';
import { useTheme } from '../src/theme';
import { Button, Circ, Field, Glass, Huge, Icon, styles, T } from '../src/ui';

export default function JobCv() {
  const th = useTheme();
  const insets = useSafeAreaInsets();
  const [list, setList] = useState<Resume[]>([]);
  const [resumeId, setResumeId] = useState<number | null>(null);
  const [job, setJob] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    resumes().then((r) => {
      setList(r);
      setResumeId((id) => id ?? r[0]?.id ?? null);
    }, () => setError(t('error')));
    return () => {
      if (timer.current) clearTimeout(timer.current);
    };
  }, []);

  const fail = (e: unknown) => {
    setBusy(false);
    setError(e instanceof ApiError && e.serverMessage ? e.serverMessage : t('error'));
  };

  const poll = (id: number, name: string) => {
    timer.current = setTimeout(async () => {
      try {
        const g = await generation(id);
        if (g.status === 'completed' && g.metadata?.pdf_generated) {
          router.replace({ pathname: '/preview', params: { path: `/cv_generations/${id}/download_pdf`, name } });
        } else if (g.status === 'failed' || g.status === 'cancelled') fail(null);
        else poll(id, name);
      } catch (e) {
        fail(e);
      }
    }, 3000);
  };

  const start = async () => {
    if (!resumeId) return;
    setBusy(true);
    setError(null);
    try {
      const name = list.find((r) => r.id === resumeId)?.complete_name?.trim() || t('jobCv');
      poll(await generate(resumeId, job.trim()), name);
    } catch (e) {
      fail(e);
    }
  };

  return (
    <ScrollView
      style={{ flex: 1, backgroundColor: th.bg }}
      contentContainerStyle={{ padding: 12, paddingBottom: insets.bottom + 24 }}
      keyboardShouldPersistTaps="handled"
      automaticallyAdjustKeyboardInsets
    >
      <View style={styles.nav}>
        <Circ icon="close" onPress={() => router.back()} />
      </View>
      <Huge style={{ paddingHorizontal: 8, marginBottom: 18 }}>{t('fitJob')}</Huge>
      <View style={{ gap: 8 }}>
        <Field label={t('jobDescription')} value={job} onChangeText={setJob} multiline style={{ minHeight: 140, textAlignVertical: 'top' }} />
        {list.map((r) => {
          const on = r.id === resumeId;
          return (
            <Pressable key={r.id} onPress={() => setResumeId(r.id)} accessibilityRole="radio" accessibilityState={{ selected: on }}>
              <Glass style={[styles.row, { gap: 12, paddingHorizontal: 16, paddingVertical: 14, borderRadius: 20 }, on && { borderWidth: 1.5, borderColor: th.mtext }]}>
                <T w={600} size={16} style={{ flex: 1 }} numberOfLines={1}>
                  {r.complete_name?.trim() || t('yourCv')}
                </T>
                {on && <Icon name="check" size={20} color={th.mtext} />}
              </Glass>
            </Pressable>
          );
        })}
      </View>
      {error && (
        <T w={500} size={15} color={th.err} style={{ marginTop: 16, paddingHorizontal: 8 }}>
          {error}
        </T>
      )}
      <View style={{ marginTop: 20 }}>
        <Button
          tint
          label={busy ? t('generating') : t('generate')}
          busy={busy}
          disabled={!resumeId || job.trim().length === 0}
          onPress={start}
        />
      </View>
    </ScrollView>
  );
}
