import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { AnnouncerProvider } from "./a11y/announcer";
import { StateAnnouncer } from "./a11y/StateAnnouncer";
import { FileDropOffer } from "./components/carnet/FileDropOffer";
import { AppMark } from "./components/Icon";
import { Sidebar } from "./components/Sidebar";
import { TitleBar } from "./components/TitleBar";
import { BridgeProvider, type Bridge } from "./ipc/bridge";
import { I18nProvider, selectActiveLocale, useMessages } from "./i18n";
import { COMMON } from "./i18n/common";
import { hasConsent } from "./labels/fr";
import { ActivityScreen } from "./screens/ActivityScreen";
import { CarnetScreen } from "./screens/CarnetScreen";
import { DictionaryScreen } from "./screens/DictionaryScreen";
import { FirstRun } from "./screens/FirstRun";
import { HistoryScreen } from "./screens/HistoryScreen";
import { Home } from "./screens/Home";
import { SettingsScreen } from "./screens/SettingsScreen";
import { ShortcutsScreen } from "./screens/ShortcutsScreen";
import { StyleScreen } from "./screens/StyleScreen";
import { AccessProvider } from "./state/access";
import { DraftSafetyProvider } from "./state/draftSafety";
import {
  NavigationContext,
  type FirstRunStep,
  type Navigation,
  type Section,
  type SettingsSection,
  type View,
} from "./state/navigation";
import { PlatformProvider } from "./state/platform";
import { SettingsProvider, useSettings } from "./state/settings";
import { UiStateProvider, useUiState, useUiStore } from "./state/ui";
import { AppearanceProvider } from "./themes/AppearanceProvider";
import { ThemeBackdrop } from "./themes/slots";
import "./styles/layout.css";

function LocaleBridge({ children }: { children: ReactNode }) {
  const { state } = useUiStore();
  const { settings } = useSettings();
  return <I18nProvider locale={selectActiveLocale(settings?.uiLanguage, state?.uiLanguage)}>{children}</I18nProvider>;
}

/** Everything the screens need: bridge, live region, the stores and the appearance. */
export function AppProviders({ bridge, children }: { bridge: Bridge; children: ReactNode }) {
  return (
    <BridgeProvider bridge={bridge}>
      <PlatformProvider>
        <AnnouncerProvider>
          <UiStateProvider>
            <SettingsProvider>
              <LocaleBridge>
                <AppearanceProvider>
                  <AccessProvider>
                    <DraftSafetyProvider>{children}</DraftSafetyProvider>
                  </AccessProvider>
                </AppearanceProvider>
              </LocaleBridge>
            </SettingsProvider>
          </UiStateProvider>
        </AnnouncerProvider>
      </PlatformProvider>
    </BridgeProvider>
  );
}

export default function App() {
  const { state, failed } = useUiStore();
  const m = useMessages(COMMON).app;
  if (!state) {
    return (
      <div className="frame">
        <ThemeBackdrop />
        <TitleBar />
        <main className="startup" id="main">
          <AppMark className="startup__mark" />
          <h1 className="startup__title">Sambler</h1>
          <p role={failed ? "alert" : undefined} className="muted">
            {failed ? m.notResponding : m.loading}
          </p>
        </main>
      </div>
    );
  }
  return <Shell />;
}

interface Target {
  section?: Section;
  nonce: number;
}

function Shell() {
  const state = useUiState();
  const [firstRun, setFirstRun] = useState<FirstRunStep | null>(() =>
    hasConsent(state.availability) ? null : "consent",
  );
  const [view, setView] = useState<View>("home");
  const [target, setTarget] = useState<Target>({ nonce: 0 });
  // Focus follows navigation, but the window does not grab focus at startup.
  const [navigated, setNavigated] = useState(false);

  const go = useCallback((next: View, section?: Section) => {
    setNavigated(true);
    setFirstRun(null);
    setView(next);
    setTarget((current) => ({ section, nonce: current.nonce + 1 }));
  }, []);
  const openFirstRun = useCallback((step: FirstRunStep = "consent") => {
    setNavigated(true);
    setFirstRun(step);
  }, []);
  const navigation = useMemo<Navigation>(() => ({ view, go, openFirstRun }), [view, go, openFirstRun]);

  return (
    <NavigationContext.Provider value={navigation}>
      <StateAnnouncer />
      {firstRun ? (
        <div className="frame">
          <ThemeBackdrop />
          <TitleBar showBrand />
          <FirstRun key={firstRun} initialStep={firstRun} openedByPerson={navigated} onClose={() => go("home")} />
        </div>
      ) : (
        <MainLayout view={view} target={target} autoFocus={navigated} />
      )}
    </NavigationContext.Provider>
  );
}

interface MainLayoutProps {
  view: View;
  target: Target;
  autoFocus: boolean;
}

function MainLayout({ view, target, autoFocus }: MainLayoutProps) {
  const mainRef = useRef<HTMLElement>(null);
  const m = useMessages(COMMON).app;

  // After navigation, move focus to the new screen's title (a targeted
  // section takes the focus itself).
  useEffect(() => {
    if (!autoFocus || target.section) return;
    mainRef.current?.scrollTo?.({ top: 0 });
    mainRef.current?.querySelector<HTMLElement>("[data-screen-title]")?.focus();
  }, [view, target, autoFocus]);

  const settingsSection = view === "settings" ? (target.section as SettingsSection | undefined) : undefined;

  return (
    <div className="app">
      <ThemeBackdrop />
      <a
        className="skip-link"
        href="#main"
        onClick={(event) => {
          event.preventDefault();
          mainRef.current?.focus();
        }}
      >
        {m.skipToContent}
      </a>
      <TitleBar showBrand />
      <Sidebar />
      <main className="main" id="main" ref={mainRef} tabIndex={-1}>
        <div className="main__inner">
          {view === "home" ? (
            <Home focusRecents={target.section === "home-recents" ? target.nonce : 0} />
          ) : view === "carnet" ? (
            <CarnetScreen />
          ) : view === "dictionary" ? (
            <DictionaryScreen />
          ) : view === "shortcuts" ? (
            <ShortcutsScreen />
          ) : view === "style" ? (
            <StyleScreen />
          ) : view === "history" ? (
            <HistoryScreen />
          ) : view === "activity" ? (
            <ActivityScreen />
          ) : (
            <SettingsScreen section={settingsSection} nonce={target.nonce} />
          )}
        </div>
      </main>
      <FileDropOffer />
    </div>
  );
}
