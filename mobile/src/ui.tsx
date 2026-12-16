import { GlassView, isLiquidGlassAvailable } from 'expo-glass-effect';
import { useEffect, useState, type ReactElement, type ReactNode } from 'react';
import {
  ActivityIndicator,
  Keyboard,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
  type RefreshControlProps,
  type StyleProp,
  type TextInputProps,
  type TextProps,
  type TextStyle,
  type ViewStyle,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import Svg, { Circle, Defs, G, LinearGradient, Path, Rect, Stop } from 'react-native-svg';
import { lang, rtl } from './i18n';
import { font, gold, green, green2, useTheme, type Weight } from './theme';

const liquid = isLiquidGlassAvailable();

// Space the floating tab bar takes at the bottom of a tab screen.
export const TAB_SPACE = 104;

export function Glass({ style, tint, children }: { style?: StyleProp<ViewStyle>; tint?: boolean; children?: ReactNode }) {
  const th = useTheme();
  if (liquid) {
    return (
      <GlassView glassEffectStyle="regular" tintColor={tint ? green : undefined} style={[styles.clip, style]}>
        {children}
      </GlassView>
    );
  }
  return (
    <View
      style={[
        styles.clip,
        { backgroundColor: tint ? green : th.glass, borderColor: tint ? 'rgba(214,184,119,0.6)' : th.line, borderWidth: StyleSheet.hairlineWidth },
        style,
      ]}
    >
      {children}
    </View>
  );
}

export function T({
  w = 400,
  size = 16,
  color,
  style,
  ...rest
}: TextProps & { w?: Weight; size?: number; color?: string }) {
  const th = useTheme();
  return <Text {...rest} style={[{ color: color ?? th.ink, fontSize: size, textAlign: 'auto' }, font(w), style]} />;
}

// Big tight heading, like the mockups.
export function Huge({ children, style }: { children: ReactNode; style?: StyleProp<TextStyle> }) {
  const ar = lang === 'ar';
  return (
    <T w={ar ? 700 : 800} size={ar ? 40 : 46} style={[{ letterSpacing: ar ? 0 : -2.5, lineHeight: ar ? 50 : 46 }, style]}>
      {children}
    </T>
  );
}

// The Seera mark from app/views/shared/_logo_mark.html.erb on the green tile.
export function Logo({ size = 38 }: { size?: number }) {
  const stroke = { fill: 'none', stroke: '#fff', strokeWidth: 16, strokeLinecap: 'round', strokeLinejoin: 'round' } as const;
  return (
    <Svg width={size} height={size} viewBox="0 0 100 100">
      <Defs>
        <LinearGradient id="seeraTile" x1="0" y1="0" x2="1" y2="1">
          <Stop offset="0" stopColor={green} />
          <Stop offset="1" stopColor={green2} />
        </LinearGradient>
      </Defs>
      <Rect width="100" height="100" rx="30" fill="url(#seeraTile)" />
      <G transform="translate(18.5 18.5) scale(0.3706) translate(-15 -22)">
        <Path d="M164 84 V98 Q164 112 151 112 Q138 112 138 98 V74" {...stroke} />
        <Path d="M138 98 Q138 112 125 112 Q112 112 112 98 V62" {...stroke} />
        <Path d="M112 98 C112 142 98 168 72 168 C47 168 34 150 36 124" {...stroke} />
        <Path d="M164 37 L167.5 48.5 L179 52 L167.5 55.5 L164 67 L160.5 55.5 L149 52 L160.5 48.5 Z" fill={gold} />
      </G>
    </Svg>
  );
}

const ICONS = {
  doc: <><Path d="M7 3h7l5 5v13H7z" strokeLinejoin="round" /><Path d="M14 3v5h5M10 13h6M10 17h4" strokeLinecap="round" /></>,
  gauge: <><Path d="M4 16a8 8 0 1 1 16 0" strokeLinecap="round" /><Path d="M12 16l4-5" strokeLinecap="round" /><Circle cx="12" cy="16" r="1.6" fill="currentColor" /></>,
  chat: <Path d="M5 5h14a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-8l-4 3v-3H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2z" strokeLinejoin="round" />,
  person: <><Circle cx="12" cy="8" r="4" /><Path d="M4 20c1.5-3.5 4.5-5 8-5s6.5 1.5 8 5" strokeLinecap="round" /></>,
  plus: <Path d="M12 5v14M5 12h14" strokeWidth={2.2} strokeLinecap="round" />,
  back: <Path d="M15 5l-7 7 7 7" strokeWidth={2.2} strokeLinecap="round" strokeLinejoin="round" />,
  close: <Path d="M6 6l12 12M18 6L6 18" strokeWidth={2.2} strokeLinecap="round" />,
  check: <Path d="M5 12.5l4.5 4.5L19 7.5" strokeWidth={2.2} strokeLinecap="round" strokeLinejoin="round" />,
  chevD: <Path d="M6 9l6 6 6-6" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" />,
  share: <Path d="M12 3v12M8 7l4-4 4 4M6 11H5v9h14v-9h-1" strokeWidth={1.9} strokeLinecap="round" strokeLinejoin="round" />,
  down: <Path d="M12 4v11M7 10l5 5 5-5M5 20h14" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" />,
  upload: <Path d="M12 16V5M7 10l5-5 5 5M5 19h14" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" />,
  trash: <Path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13" strokeLinejoin="round" />,
  out: <Path d="M14 4h4a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-4M10 8l-4 4 4 4M6 12h10" strokeLinecap="round" strokeLinejoin="round" />,
  send: <Path d="M12 19V5M6 11l6-6 6 6" strokeWidth={2.4} strokeLinecap="round" strokeLinejoin="round" />,
};

export type IconName = keyof typeof ICONS;

// Mockup icons. `back` mirrors in Arabic.
export function Icon({ name, size = 22, color }: { name: IconName; size?: number; color?: string }) {
  const th = useTheme();
  return (
    <Svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke={color ?? th.ink}
      color={color ?? th.ink}
      strokeWidth={1.8}
      style={name === 'back' && rtl ? { transform: [{ scaleX: -1 }] } : undefined}
    >
      {ICONS[name]}
    </Svg>
  );
}

export function Circ({ icon, onPress, tint, label }: { icon: IconName; onPress: () => void; tint?: boolean; label?: string }) {
  return (
    <Pressable onPress={onPress} accessibilityRole="button" accessibilityLabel={label ?? icon} hitSlop={6}>
      <Glass tint={tint} style={styles.circ}>
        <Icon name={icon} color={tint ? '#fff' : undefined} />
      </Glass>
    </Pressable>
  );
}

export function Button({
  label,
  onPress,
  tint,
  icon,
  disabled,
  busy,
  color,
}: {
  label: string;
  onPress: () => void;
  tint?: boolean;
  icon?: IconName;
  disabled?: boolean;
  busy?: boolean;
  color?: string;
}) {
  const th = useTheme();
  const ink = color ?? (tint ? '#fff' : th.ink);
  return (
    <Pressable onPress={onPress} disabled={disabled || busy} accessibilityRole="button" style={{ opacity: disabled ? 0.45 : 1 }}>
      <Glass tint={tint} style={styles.button}>
        {busy ? <ActivityIndicator color={ink} /> : icon ? <Icon name={icon} size={20} color={ink} /> : null}
        <T w={600} size={17} color={ink}>
          {label}
        </T>
      </Glass>
    </Pressable>
  );
}

export function Field({ label, style, ...input }: TextInputProps & { label: string }) {
  const th = useTheme();
  return (
    <Glass style={styles.field}>
      <T w={500} size={12.5} color={th.ink3}>
        {label}
      </T>
      <TextInput
        placeholderTextColor={th.ink3}
        selectionColor={green}
        {...input}
        style={[{ color: th.ink, fontSize: 16.5, marginTop: 3, textAlign: rtl ? 'right' : 'left' }, font(400), style]}
      />
    </Glass>
  );
}

export function Chip({ label, tone = 'ok' }: { label: string; tone?: 'ok' | 'gold' | 'warn' }) {
  const th = useTheme();
  const tones = {
    ok: [`${green}26`, th.mtext],
    gold: [`${gold}42`, th.gink],
    warn: [`${th.warn}2b`, th.warn],
  } as const;
  const [bg, fg] = tones[tone];
  return (
    <View style={[styles.chip, { backgroundColor: bg }]}>
      <T w={600} size={13} color={fg}>
        {label}
      </T>
    </View>
  );
}

// Green to gold, like the mockup bars. Fills from the reading start.
export function Bar({ value }: { value: number }) {
  const th = useTheme();
  const pct = Math.max(0, Math.min(100, value));
  return (
    <View style={[styles.bar, { backgroundColor: th.fill }]}>
      <Svg width="100%" height="6" style={rtl ? { transform: [{ scaleX: -1 }] } : undefined}>
        <Defs>
          <LinearGradient id="seeraBar" x1="0" y1="0" x2="1" y2="0">
            <Stop offset="0" stopColor={green} />
            <Stop offset="0.75" stopColor={green2} />
            <Stop offset="1" stopColor={gold} />
          </LinearGradient>
        </Defs>
        <Rect width={`${pct}%`} height="6" rx="3" fill="url(#seeraBar)" />
      </Svg>
    </View>
  );
}

export function ScoreRing({ score, size = 128 }: { score: number; size?: number }) {
  const th = useTheme();
  const v = Math.max(0, Math.min(100, score));
  const r = 54;
  const c = 2 * Math.PI * r;
  return (
    <View style={{ width: size, height: size }}>
      <Svg width={size} height={size} viewBox="0 0 128 128" style={{ transform: [{ rotate: '-90deg' }] }}>
        <Defs>
          <LinearGradient id="seeraRing" x1="0" y1="0" x2="1" y2="1">
            <Stop offset="0" stopColor={green} />
            <Stop offset="0.7" stopColor={green2} />
            <Stop offset="1" stopColor={gold} />
          </LinearGradient>
        </Defs>
        <Circle cx="64" cy="64" r={r} fill="none" stroke={th.fill} strokeWidth={11} />
        <Circle
          cx="64"
          cy="64"
          r={r}
          fill="none"
          stroke="url(#seeraRing)"
          strokeWidth={11}
          strokeLinecap="round"
          strokeDasharray={`${(c * v) / 100} ${c}`}
        />
      </Svg>
      <View style={[StyleSheet.absoluteFill, styles.center]}>
        <T w={500} size={size * 0.34} style={{ letterSpacing: -2, fontVariant: ['tabular-nums'] }}>
          {Math.round(v)}
        </T>
      </View>
    </View>
  );
}

// A tab screen: safe area, huge title, room for the floating tab bar.
export function Screen({
  title,
  right,
  children,
  refresh,
}: {
  title?: string;
  right?: ReactNode;
  children: ReactNode;
  refresh?: ReactElement<RefreshControlProps>;
}) {
  const th = useTheme();
  const insets = useSafeAreaInsets();
  return (
    <ScrollView
      style={{ flex: 1, backgroundColor: th.bg }}
      contentContainerStyle={{ paddingTop: insets.top + 8, paddingBottom: insets.bottom + TAB_SPACE, paddingHorizontal: 12 }}
      keyboardShouldPersistTaps="handled"
      keyboardDismissMode="interactive"
      automaticallyAdjustKeyboardInsets
      refreshControl={refresh}
    >
      {right ? <View style={styles.nav}>{right}</View> : null}
      {title ? <Huge style={{ paddingHorizontal: 8, marginBottom: 18 }}>{title}</Huge> : null}
      {children}
    </ScrollView>
  );
}

export function useKeyboardShown(): boolean {
  const [shown, setShown] = useState(false);
  useEffect(() => {
    const a = Keyboard.addListener('keyboardWillShow', () => setShown(true));
    const b = Keyboard.addListener('keyboardWillHide', () => setShown(false));
    return () => {
      a.remove();
      b.remove();
    };
  }, []);
  return shown;
}

export const styles = StyleSheet.create({
  clip: { overflow: 'hidden' },
  center: { alignItems: 'center', justifyContent: 'center' },
  row: { flexDirection: 'row', alignItems: 'center' },
  circ: { width: 44, height: 44, borderRadius: 22, alignItems: 'center', justifyContent: 'center' },
  button: { height: 54, borderRadius: 27, flexDirection: 'row', alignItems: 'center', justifyContent: 'center', gap: 10, paddingHorizontal: 20 },
  field: { borderRadius: 20, paddingHorizontal: 16, paddingVertical: 11 },
  chip: { minHeight: 28, paddingHorizontal: 11, paddingVertical: 4, borderRadius: 14, alignSelf: 'flex-start', justifyContent: 'center' },
  bar: { height: 6, borderRadius: 3, overflow: 'hidden' },
  nav: { height: 56, flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: 10, paddingHorizontal: 4 },
  card: { borderRadius: 26, padding: 16 },
});
