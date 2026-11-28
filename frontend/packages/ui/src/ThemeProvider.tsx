import {
  type ReactNode,
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
} from "react";
import {
  DEFAULT_THEME,
  type ThemeMode,
  type ThemeStorage,
  buildThemeCss,
  nextTheme,
  readStoredTheme,
  writeStoredTheme,
} from "./theme";

interface ThemeContextValue {
  theme: ThemeMode;
  setTheme: (mode: ThemeMode) => void;
  toggleTheme: () => void;
}

const ThemeContext = createContext<ThemeContextValue | null>(null);

function browserStorage(): ThemeStorage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

const THEME_CSS = buildThemeCss();

export interface ThemeProviderProps {
  children: ReactNode;
  /** Overrides storage (tests, previews). Defaults to `localStorage`. */
  storage?: ThemeStorage | null;
  initialTheme?: ThemeMode;
}

export function ThemeProvider({ children, storage, initialTheme }: ThemeProviderProps) {
  const store = storage === undefined ? browserStorage() : storage;
  const [theme, setThemeState] = useState<ThemeMode>(() => initialTheme ?? readStoredTheme(store));

  useEffect(() => {
    if (typeof document === "undefined") return;
    document.documentElement.dataset.theme = theme;
  }, [theme]);

  const setTheme = useCallback(
    (mode: ThemeMode) => {
      setThemeState(mode);
      writeStoredTheme(store, mode);
    },
    [store],
  );
  const toggleTheme = useCallback(() => setTheme(nextTheme(theme)), [setTheme, theme]);

  const value = useMemo(() => ({ theme, setTheme, toggleTheme }), [theme, setTheme, toggleTheme]);
  return (
    <ThemeContext.Provider value={value}>
      <style>{THEME_CSS}</style>
      {children}
    </ThemeContext.Provider>
  );
}

const FALLBACK: ThemeContextValue = {
  theme: DEFAULT_THEME,
  setTheme: () => undefined,
  toggleTheme: () => undefined,
};

export function useTheme(): ThemeContextValue {
  return useContext(ThemeContext) ?? FALLBACK;
}
