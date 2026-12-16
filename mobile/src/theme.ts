import { useColorScheme } from 'react-native';
import { lang } from './i18n';

export const green = '#0b7f48';
export const green2 = '#2fb374';
export const gold = '#d6b877';

const light = {
  dark: false,
  bg: '#fbfbfc',
  stage: '#ebecea',
  ink: '#0a0c0b',
  ink2: '#5f6662',
  ink3: '#8b928e',
  line: 'rgba(10,12,11,0.08)',
  fill: 'rgba(10,12,11,0.05)',
  glass: 'rgba(255,255,255,0.78)',
  mtext: '#0b7f48',
  gink: '#9a7a2e',
  warn: '#e0892b',
  err: '#d9604c',
};

const dark: typeof light = {
  dark: true,
  bg: '#08090a',
  stage: '#141615',
  ink: '#f3f5f4',
  ink2: '#a3aaa6',
  ink3: '#737a76',
  line: 'rgba(255,255,255,0.08)',
  fill: 'rgba(255,255,255,0.07)',
  glass: 'rgba(22,26,24,0.76)',
  mtext: '#3fbf7f',
  gink: '#e3c98a',
  warn: '#f0a04b',
  err: '#e0715f',
};

export type Theme = typeof light;

export function useTheme(): Theme {
  return useColorScheme() === 'dark' ? dark : light;
}

export type Weight = 400 | 500 | 600 | 700 | 800;

const families: Record<'en' | 'ar', Record<Weight, string>> = {
  en: {
    400: 'BricolageGrotesque_400Regular',
    500: 'BricolageGrotesque_500Medium',
    600: 'BricolageGrotesque_600SemiBold',
    700: 'BricolageGrotesque_700Bold',
    800: 'BricolageGrotesque_800ExtraBold',
  },
  ar: {
    400: 'ReadexPro_400Regular',
    500: 'ReadexPro_500Medium',
    600: 'ReadexPro_600SemiBold',
    700: 'ReadexPro_700Bold',
    800: 'ReadexPro_700Bold',
  },
};

let fontsLoaded = false;
export function setFontsLoaded(ok: boolean) {
  fontsLoaded = ok;
}

// The system font (with the same weight) until the brand fonts load.
export function font(weight: Weight): { fontFamily?: string; fontWeight?: `${Weight}` } {
  return fontsLoaded ? { fontFamily: families[lang][weight] } : { fontWeight: `${weight}` };
}
