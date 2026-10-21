/** @type {import('tailwindcss').Config} */
export default {
  // Workspace members live next to each other; keep the globs relative to this
  // config file so moving a workspace only means editing this list.
  content: {
    relative: true,
    files: [
      './index.html',
      './shell/**/*.{js,ts,jsx,tsx}',
      './sdk/**/*.{js,ts,jsx,tsx}',
      './components/**/*.{js,ts,jsx,tsx}',
      './features/**/*.{js,ts,jsx,tsx}',
      './extensions/**/*.{js,ts,jsx,tsx}',
      './legacy/**/*.{js,ts,jsx,tsx}',
      // `theme.test.ts` asserts on expected class names as bare strings, and the
      // pre-workspace build scanned it as part of `src/**`. Scanning only that
      // one file keeps the emitted CSS identical to the old layout without
      // picking up prose words from the path table. F7 drops the source-text
      // assertions and then this entry can go.
      './test/theme.test.ts',
    ],
  },
  theme: {
    extend: {
      colors: {
        jelly: '#00a4dc',
        apple: {
          blue: '#0A84FF',
          purple: '#BF5AF2',
          pink: '#FF375F',
          mint: '#32D74B',
          yellow: '#FFD60A',
        },
        glass: {
          surface: 'rgba(255,255,255,0.08)',
          elevated: 'rgba(255,255,255,0.12)',
          border: 'rgba(255,255,255,0.16)',
          muted: 'rgba(255,255,255,0.06)',
        },
        dark: {
          50: '#f5f5f5',
          100: '#e0e0e0',
          200: '#b0b0b0',
          300: '#808080',
          400: '#606060',
          500: '#404040',
          600: '#303030',
          700: '#202020',
          800: '#181818',
          900: '#101010',
          950: '#080808',
        },
      },
      boxShadow: {
        glass: 'var(--mt-shadow-glass)',
        glow: 'var(--mt-shadow-glow)',
        card: 'var(--mt-shadow-card)',
      },
      backgroundImage: {
        aurora: 'radial-gradient(circle at 18% 8%, var(--mt-color-bg-glow), transparent 32%), linear-gradient(135deg, var(--mt-color-bg-start) 0%, var(--mt-color-bg-mid) 42%, var(--mt-color-bg-end) 100%)',
      },
    },
  },
  plugins: [],
}
