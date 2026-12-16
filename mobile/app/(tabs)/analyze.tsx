import * as DocumentPicker from 'expo-document-picker';
import { useEffect, useRef, useState } from 'react';
import { Pressable, View } from 'react-native';
import { analysis, analysisStatus, analyze, ApiError, type Results } from '../../src/api';
import { t, type Key } from '../../src/i18n';
import { useTheme } from '../../src/theme';
import { Bar, Button, Chip, Circ, Field, Glass, Icon, Screen, ScoreRing, styles, T } from '../../src/ui';

type Pdf = { uri: string; name: string };
type State = { kind: 'idle' } | { kind: 'running'; progress: number } | { kind: 'done'; results: Results };

const SECTIONS = ['ats_compatibility', 'content_quality', 'formatting', 'keyword_optimization', 'impact_statements'] as const;
const DETAILS = ['professional_summary', 'work_experience', 'education', 'skills', 'overall_structure'] as const;

export default function Analyze() {
  const th = useTheme();
  const [pdf, setPdf] = useState<Pdf | null>(null);
  const [targetJob, setTargetJob] = useState('');
  const [state, setState] = useState<State>({ kind: 'idle' });
  const [error, setError] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );

  const fail = (message: string | null) => {
    setState({ kind: 'idle' });
    setError(message || t('error'));
  };

  const poll = (id: number) => {
    timer.current = setTimeout(async () => {
      try {
        const s = await analysisStatus(id);
        if (s.failed) return fail(s.error_message);
        if (!s.completed) {
          setState({ kind: 'running', progress: s.progress ?? 0 });
          return poll(id);
        }
        const a = await analysis(id);
        if (a.results) setState({ kind: 'done', results: a.results });
        else fail(null);
      } catch (e) {
        fail(e instanceof ApiError ? e.serverMessage : null);
      }
    }, 2000);
  };

  const pick = async () => {
    const res = await DocumentPicker.getDocumentAsync({ type: 'application/pdf', copyToCacheDirectory: true });
    if (!res.canceled && res.assets[0]) setPdf({ uri: res.assets[0].uri, name: res.assets[0].name });
  };

  const upload = async () => {
    if (!pdf) return;
    setError(null);
    setState({ kind: 'running', progress: 0 });
    try {
      poll(await analyze(pdf, targetJob.trim()));
    } catch (e) {
      fail(e instanceof ApiError ? e.serverMessage : null);
    }
  };

  const reset = () => {
    setPdf(null);
    setTargetJob('');
    setState({ kind: 'idle' });
  };

  if (state.kind === 'done') {
    return (
      <Screen title={t('analyze')} right={<><View /><Circ icon="plus" label={t('again')} onPress={reset} /></>}>
        <ResultsView results={state.results} />
      </Screen>
    );
  }

  const running = state.kind === 'running';
  return (
    <Screen title={t('analyze')}>
      <View style={{ gap: 8 }}>
        <Pressable onPress={pick} disabled={running} accessibilityRole="button">
          <Glass style={[styles.row, { gap: 12, padding: 16, borderRadius: 20 }]}>
            <Icon name={pdf ? 'doc' : 'upload'} color={th.mtext} />
            <T w={600} size={16} style={{ flex: 1 }} numberOfLines={1}>
              {pdf?.name ?? t('choosePdf')}
            </T>
          </Glass>
        </Pressable>
        <Field label={t('targetJob')} value={targetJob} onChangeText={setTargetJob} editable={!running} returnKeyType="done" />
      </View>
      {running && (
        <View style={{ gap: 8, marginTop: 20, paddingHorizontal: 8 }}>
          <View style={[styles.row, { justifyContent: 'space-between' }]}>
            <T w={500} size={14} color={th.ink2}>
              {t('analyzing')}
            </T>
            <T w={600} size={14} color={th.mtext} style={{ fontVariant: ['tabular-nums'] }}>
              {Math.round(state.progress)}%
            </T>
          </View>
          <Bar value={state.progress} />
        </View>
      )}
      {error && (
        <T w={500} size={15} color={th.err} style={{ marginTop: 16, paddingHorizontal: 8 }}>
          {error}
        </T>
      )}
      {!running && (
        <View style={{ marginTop: 20 }}>
          <Button tint icon="gauge" label={t('analyze')} disabled={!pdf} onPress={upload} />
        </View>
      )}
    </Screen>
  );
}

function Heading({ children, count }: { children: string; count?: number }) {
  const th = useTheme();
  return (
    <View style={[styles.row, { justifyContent: 'space-between', paddingHorizontal: 8, marginTop: 26, marginBottom: 10 }]}>
      <T w={700} size={19}>
        {children}
      </T>
      {count != null && (
        <T size={12} color={th.ink3} style={{ fontVariant: ['tabular-nums'] }}>
          {String(count).padStart(2, '0')}
        </T>
      )}
    </View>
  );
}

function Lines({ items }: { items: string[] }) {
  const th = useTheme();
  return (
    <Glass style={[styles.card, { gap: 12 }]}>
      {items.map((x, i) => (
        <View key={i} style={[styles.row, { gap: 10, alignItems: 'flex-start' }]}>
          <Icon name="check" size={18} color={th.mtext} />
          <T size={15} style={{ flex: 1, lineHeight: 21 }}>
            {x}
          </T>
        </View>
      ))}
    </Glass>
  );
}

function ResultsView({ results }: { results: Results }) {
  const th = useTheme();
  const [open, setOpen] = useState(false);
  const sections = results.section_scores ?? {};
  const strengths = results.strengths ?? [];
  const improvements = results.improvements ?? [];
  const tips = results.ats_tips ?? [];
  const kw = results.keyword_analysis ?? {};
  const found = kw.found_keywords ?? [];
  const missing = kw.missing_keywords ?? [];
  const details = DETAILS.filter((k) => results.detailed_feedback?.[k]);

  return (
    <View>
      <Glass style={[styles.card, { borderRadius: 30, padding: 18 }]}>
        <View style={{ alignItems: 'center' }}>
          <ScoreRing score={results.overall_score ?? 0} />
        </View>
        <View style={{ gap: 11, marginTop: 18 }}>
          {SECTIONS.filter((k) => sections[k]).map((k) => (
            <View key={k} style={{ gap: 5 }}>
              <View style={[styles.row, { justifyContent: 'space-between' }]}>
                <T size={14}>{t(k)}</T>
                <T w={600} size={14} color={th.mtext} style={{ fontVariant: ['tabular-nums'] }}>
                  {Math.round(sections[k].score)}
                </T>
              </View>
              <Bar value={sections[k].score} />
            </View>
          ))}
        </View>
      </Glass>

      {strengths.length > 0 && (
        <>
          <Heading count={strengths.length}>{t('strengths')}</Heading>
          <Lines items={strengths} />
        </>
      )}

      {improvements.length > 0 && (
        <>
          <Heading count={improvements.length}>{t('improvements')}</Heading>
          <View style={{ gap: 8 }}>
            {improvements.map((item, i) => {
              const it = typeof item === 'string' ? { suggestion: item } : item;
              const p = it.priority?.toLowerCase();
              const known = p === 'high' || p === 'medium' || p === 'low';
              return (
                <Glass key={i} style={[styles.card, { gap: 6 }]}>
                  {it.priority ? <Chip label={known ? t(p as Key) : it.priority} tone={p === 'high' ? 'warn' : p === 'medium' ? 'gold' : 'ok'} /> : null}
                  {it.issue ? (
                    <T w={600} size={15.5} style={{ lineHeight: 21 }}>
                      {it.issue}
                    </T>
                  ) : null}
                  {it.suggestion ? (
                    <T size={15} color={th.ink2} style={{ lineHeight: 21 }}>
                      {it.suggestion}
                    </T>
                  ) : null}
                </Glass>
              );
            })}
          </View>
        </>
      )}

      {tips.length > 0 && (
        <>
          <Heading count={tips.length}>{t('atsTips')}</Heading>
          <Lines items={tips} />
        </>
      )}

      {found.length > 0 && (
        <>
          <Heading count={found.length}>{t('found')}</Heading>
          <View style={[styles.row, { flexWrap: 'wrap', gap: 8, paddingHorizontal: 4 }]}>
            {found.map((k) => (
              <Chip key={k} label={k} />
            ))}
          </View>
        </>
      )}

      {missing.length > 0 && (
        <>
          <Heading count={missing.length}>{t('missing')}</Heading>
          <View style={[styles.row, { flexWrap: 'wrap', gap: 8, paddingHorizontal: 4 }]}>
            {missing.map((k) => (
              <Chip key={k} label={k} tone="warn" />
            ))}
          </View>
        </>
      )}

      {kw.industry_match ? (
        <T size={15} color={th.ink2} style={{ lineHeight: 21, paddingHorizontal: 8, marginTop: 14 }}>
          {kw.industry_match}
        </T>
      ) : null}

      {details.length > 0 && (
        <>
          <Pressable onPress={() => setOpen(!open)} accessibilityRole="button" accessibilityState={{ expanded: open }}>
            <View style={[styles.row, { justifyContent: 'space-between', paddingHorizontal: 8, marginTop: 26, marginBottom: 10 }]}>
              <T w={700} size={19}>
                {t('details')}
              </T>
              <View style={open ? { transform: [{ rotate: '180deg' }] } : undefined}>
                <Icon name="chevD" size={20} color={th.ink3} />
              </View>
            </View>
          </Pressable>
          {open && (
            <Glass style={[styles.card, { gap: 16 }]}>
              {details.map((k) => (
                <View key={k} style={{ gap: 4 }}>
                  <T w={600} size={15}>
                    {t(k)}
                  </T>
                  <T size={15} color={th.ink2} style={{ lineHeight: 21 }}>
                    {results.detailed_feedback?.[k]}
                  </T>
                </View>
              ))}
            </Glass>
          )}
        </>
      )}
    </View>
  );
}
