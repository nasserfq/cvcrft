import { Tabs, type BottomTabBarProps } from 'expo-router/tabs';
import { Pressable, StyleSheet, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { t, type Key } from '../../src/i18n';
import { useSession } from '../../src/session';
import { useTheme } from '../../src/theme';
import { Glass, Icon, T, useKeyboardShown, type IconName } from '../../src/ui';

const TABS: Record<string, [Key, IconName]> = {
  index: ['cvs', 'doc'],
  analyze: ['analyze', 'gauge'],
  coach: ['coach', 'chat'],
  profile: ['profile', 'person'],
};

// The floating glass tab bar from the mockups.
function TabBar({ state, navigateToTab }: BottomTabBarProps) {
  const th = useTheme();
  const insets = useSafeAreaInsets();
  if (useKeyboardShown()) return null;
  return (
    <View style={[bar.wrap, { bottom: Math.max(insets.bottom - 6, 12) }]} pointerEvents="box-none">
      <Glass style={bar.pill}>
        {state.routes.map((route, i) => {
          const [label, icon] = TABS[route.name];
          const on = state.index === i;
          const color = on ? th.mtext : th.ink;
          return (
            <Pressable
              key={route.key}
              accessibilityRole="tab"
              accessibilityState={{ selected: on }}
              onPress={() => on || navigateToTab(route.key)}
              style={[bar.tab, on && { backgroundColor: th.fill }]}
            >
              <Icon name={icon} size={24} color={color} />
              <T w={600} size={11} color={color}>
                {t(label)}
              </T>
            </Pressable>
          );
        })}
      </Glass>
    </View>
  );
}

export default function TabsLayout() {
  const { me } = useSession();
  return (
    <Tabs screenOptions={{ headerShown: false }} tabBar={(props) => <TabBar {...props} />}>
      <Tabs.Screen name="index" />
      <Tabs.Screen name="analyze" />
      <Tabs.Protected guard={!!me?.coach}>
        <Tabs.Screen name="coach" />
      </Tabs.Protected>
      <Tabs.Screen name="profile" />
    </Tabs>
  );
}

const bar = StyleSheet.create({
  wrap: { position: 'absolute', left: 16, right: 16 },
  pill: { height: 68, borderRadius: 34, flexDirection: 'row', alignItems: 'center', paddingHorizontal: 6 },
  tab: { flex: 1, height: 56, borderRadius: 28, alignItems: 'center', justifyContent: 'center', gap: 3 },
});
