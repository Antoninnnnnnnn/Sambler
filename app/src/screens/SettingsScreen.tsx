// Réglages: every change is saved at once (save_settings) and applies to the
// next dictation; withdrawing consent applies immediately. The table of
// contents (a sticky column on a wide sheet, a row of links otherwise) marks
// the section being read.

import { useEffect, useId, useRef, useState } from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { AccessForm, AccessSummary } from "../components/AccessForm";
import { AppearanceSettings } from "../components/AppearanceSettings";
import { Card, ChoiceGroup, FieldError, Row, Switch } from "../components/controls";
import { Glyph } from "../components/Icon";
import { MicPrivacyLink, MicrophonePicker } from "../components/Microphone";
import { ShortcutField } from "../components/ShortcutField";
import { useLocale, useMessages, type Locale } from "../i18n";
import { SCREENS } from "../i18n/screens";
import { useBridge } from "../ipc/bridge";
import type { CommandError, IndicatorPosition, Language, Settings, TakeOutcome, UiLanguage } from "../ipc/contract";
import { commandErrorText, hasConsent, insertionCopy, settingSaveErrorText } from "../labels/fr";
import {
  LANGUAGE_GROUPS,
  LANGUAGES,
  languageDescription,
  languageGroupLabel,
  quickLanguages,
  selectOptionLabel,
} from "../labels/languages";
import { minutesText } from "../labels/recents";
import { useAccess } from "../state/access";
import { useUiCommands } from "../state/commands";
import { useNavigation, type SettingsSection } from "../state/navigation";
import { LinuxA11yNotice, MacPermissionsCard, usePlatformInfo, WaylandSetupCard } from "../state/platform";
import { useSettings, type SettingsField } from "../state/settings";
import { useUiState } from "../state/ui";
import { useAction } from "../state/useAction";
import { ScreenHeader } from "./ScreenHeader";
import "./SettingsScreen.css";

const SECTION_IDS: SettingsSection[] = [
  "appearance",
  "microphone",
  "shortcut",
  "language",
  "insertion",
  "destination",
  "indicator",
  "recents",
  "startup",
  "access",
  "privacy",
];

export const sectionAnchor = (section: SettingsSection) => `settings-${section}`;

function saveErrorText(error: CommandError | undefined, locale: Locale): string | undefined {
  return error ? settingSaveErrorText(error, locale) : undefined;
}

function micAccessDenied(outcome: TakeOutcome | null): boolean {
  if (!outcome) return false;
  if (outcome.kind === "refused" && outcome.reason.kind === "microphone") {
    return outcome.reason.error.kind === "access-denied";
  }
  if (outcome.kind === "interrupted" && outcome.reason.kind === "microphone") {
    return outcome.reason.error.kind === "access-denied";
  }
  return false;
}

function jumpTo(section: SettingsSection) {
  const target = document.getElementById(sectionAnchor(section));
  target?.scrollIntoView?.({ block: "start" });
  target?.focus({ preventScroll: true });
}

/**
 * The section being read, for the table of contents: the first one (in
 * document order) crossing the top third of the scrolling sheet, or the last
 * one once the sheet is scrolled to the end. A jump sets it at once.
 */
function useCurrentSection(enabled: boolean, target: SettingsSection | undefined, nonce?: number) {
  const [current, setCurrent] = useState<SettingsSection>(target ?? SECTION_IDS[0]);
  const layoutRef = useRef<HTMLDivElement>(null);
  // Opened on a section (from another screen): its jump settles first.
  const holdUntil = useRef(target ? Date.now() + 800 : 0);

  useEffect(() => {
    if (!target) return;
    holdUntil.current = Date.now() + 800;
    setCurrent(target);
  }, [target, nonce]);

  useEffect(() => {
    const root = layoutRef.current?.closest<HTMLElement>(".main");
    if (!enabled || !root || typeof IntersectionObserver === "undefined") return;
    const visible = new Set<string>();
    const pick = () => {
      if (Date.now() < holdUntil.current) return;
      const atEnd = root.scrollTop > 0 && root.scrollTop + root.clientHeight >= root.scrollHeight - 2;
      const section = atEnd
        ? SECTION_IDS[SECTION_IDS.length - 1]
        : SECTION_IDS.find((id) => visible.has(sectionAnchor(id)));
      if (section) setCurrent(section);
    };
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) visible.add(entry.target.id);
          else visible.delete(entry.target.id);
        }
        pick();
      },
      { root, rootMargin: "0px 0px -66% 0px", threshold: 0 },
    );
    for (const id of SECTION_IDS) {
      const element = document.getElementById(sectionAnchor(id));
      if (element) observer.observe(element);
    }
    root.addEventListener("scroll", pick, { passive: true });
    return () => {
      observer.disconnect();
      root.removeEventListener("scroll", pick);
    };
  }, [enabled]);

  const choose = (section: SettingsSection) => {
    // The jump itself scrolls: let it settle before following the scroll again.
    holdUntil.current = Date.now() + 500;
    setCurrent(section);
  };

  return { current, choose, layoutRef };
}

export function SettingsScreen({ section, nonce }: { section?: SettingsSection; nonce?: number }) {
  const locale = useLocale();
  const m = useMessages(SCREENS);
  const { platform } = usePlatformInfo();
  const { settings, loadFailed, errors, update, reload } = useSettings();
  const state = useUiState();
  const loaded = settings !== null;
  const toc = useCurrentSection(loaded, section, nonce);

  useEffect(() => {
    if (section && loaded) jumpTo(section);
  }, [section, nonce, loaded]);

  if (!settings) {
    return (
      <div className="screen">
        <ScreenHeader title={m.settings.title} />
        {loadFailed ? (
          <div className="stack stack--tight">
            <FieldError>{m.settings.loadFailed}</FieldError>
            <div className="btn-row">
              <button type="button" className="btn" onClick={reload}>
                {m.common.retry}
              </button>
            </div>
          </div>
        ) : (
          <p className="muted">{m.settings.loading}</p>
        )}
      </div>
    );
  }

  const set = (field: SettingsField, patch: (current: Settings) => Settings) => update(field, patch);
  const error = (field: SettingsField) => saveErrorText(errors[field], locale);
  const linux = platform.os === "linux";
  const macos = platform.os === "macos";
  const windows = platform.os === "windows";
  const wayland = platform.displayServer === "wayland";
  const insertion = insertionCopy(locale, platform.os);

  return (
    <div className="screen settings">
      <ScreenHeader title={m.settings.title}>{m.settings.lead}</ScreenHeader>

      <div className="settings__layout" ref={toc.layoutRef}>
        <nav className="settings__toc" aria-label={m.settings.tocAriaLabel}>
          <ul>
            {SECTION_IDS.map((id) => (
              <li key={id}>
                <a
                  href={`#${sectionAnchor(id)}`}
                  aria-current={toc.current === id ? "true" : undefined}
                  onClick={(event) => {
                    event.preventDefault();
                    toc.choose(id);
                    jumpTo(id);
                  }}
                >
                  {m.settings.sections[id]}
                </a>
              </li>
            ))}
          </ul>
        </nav>

        <div className="settings__sections">
          <WaylandSetupCard headingLevel={2} />
          <LinuxA11yNotice headingLevel={2} />
          <MacPermissionsCard headingLevel={2} />

          <AppearanceSettings id={sectionAnchor("appearance")} />

          <Card id={sectionAnchor("microphone")} title={m.settings.microphone.title}>
            <MicrophonePicker />
            {micAccessDenied(state.lastOutcome) ? (
              <div className="stack stack--tight">
                <FieldError>
                  {macos
                    ? m.settings.microphone.accessDeniedMacos
                    : linux
                      ? m.settings.microphone.accessDeniedLinux
                      : m.settings.microphone.accessDenied}
                </FieldError>
                <MicPrivacyLink />
              </div>
            ) : null}
            {windows ? (
              <ChoiceGroup
                legend={m.settings.microphone.audioModeLegend}
                name="micAudioMode"
                value={settings.micAudioMode ?? "speech"}
                options={[
                  {
                    value: "speech",
                    label: m.settings.microphone.audioSpeechLabel,
                    description: m.settings.microphone.audioSpeechDesc,
                  },
                  {
                    value: "raw",
                    label: m.settings.microphone.audioRawLabel,
                    description: m.settings.microphone.audioRawDesc,
                  },
                ]}
                onChange={(micAudioMode) => void set("micAudioMode", (s) => ({ ...s, micAudioMode }))}
                error={error("micAudioMode")}
              />
            ) : null}
            <ChoiceGroup
              legend={m.settings.microphone.warmModeLegend}
              name="micWarmMode"
              value={settings.micWarmMode ?? "warm-after-use"}
              options={[
                {
                  value: "warm-after-use",
                  label: m.settings.microphone.warmAfterUseLabel,
                  description: linux
                    ? m.settings.microphone.warmAfterUseDescLinux
                    : m.settings.microphone.warmAfterUseDesc,
                },
                {
                  value: "pre-roll",
                  label: macos
                    ? m.settings.microphone.warmPreRollLabelMacos
                    : linux
                      ? m.settings.microphone.warmPreRollLabelLinux
                      : m.settings.microphone.warmPreRollLabel,
                  description: macos
                    ? m.settings.microphone.warmPreRollDescMacos
                    : linux
                      ? m.settings.microphone.warmPreRollDescLinux
                      : m.settings.microphone.warmPreRollDesc,
                },
                {
                  value: "on-demand",
                  label: m.settings.microphone.warmOnDemandLabel,
                  description: m.settings.microphone.warmOnDemandDesc,
                },
              ]}
              onChange={(micWarmMode) => void set("micWarmMode", (s) => ({ ...s, micWarmMode }))}
              error={error("micWarmMode")}
            />
          </Card>

          <Card id={sectionAnchor("shortcut")} title={m.settings.shortcut.title}>
            <ShortcutField
              value={settings.shortcut}
              onChange={(shortcut) => set("shortcut", (s) => ({ ...s, shortcut }))}
              error={errors.shortcut}
            />
            <ChoiceGroup
              legend={m.settings.shortcut.gestureLegend}
              name="gesture"
              value={settings.gesture}
              options={[
                {
                  value: "hold",
                  label: m.settings.shortcut.holdLabel,
                  description: m.settings.shortcut.holdDesc,
                },
                {
                  value: "toggle",
                  label: m.settings.shortcut.toggleLabel,
                  description: m.settings.shortcut.toggleDesc,
                },
                {
                  value: "smart",
                  label: m.settings.shortcut.smartLabel,
                  description: m.settings.shortcut.smartDesc,
                },
              ]}
              onChange={(gesture) => void set("gesture", (s) => ({ ...s, gesture }))}
              error={error("gesture")}
            />
            <Switch
              label={m.settings.shortcut.cancelWithEscapeLabel}
              description={m.settings.shortcut.cancelWithEscapeDesc}
              checked={settings.cancelWithEscape}
              onChange={(cancelWithEscape) => void set("cancelWithEscape", (s) => ({ ...s, cancelWithEscape }))}
              error={error("cancelWithEscape")}
            />
          </Card>

          <Card id={sectionAnchor("language")} title={m.settings.language.title} description={m.settings.language.desc}>
            <ChoiceGroup<UiLanguage>
              legend={m.settings.language.uiLanguageLabel}
              name="uiLanguage"
              variant="segmented"
              value={settings.uiLanguage ?? "system"}
              description={m.settings.language.uiLanguageDesc}
              options={[
                {
                  value: "system",
                  label: macos
                    ? m.settings.language.uiLanguageSystemMacos
                    : linux
                      ? m.settings.language.uiLanguageSystemLinux
                      : m.settings.language.uiLanguageSystem,
                },
                { value: "fr", label: m.settings.language.uiLanguageFr },
                { value: "en", label: m.settings.language.uiLanguageEn },
              ]}
              onChange={(uiLanguage) => void set("uiLanguage", (s) => ({ ...s, uiLanguage }))}
              error={error("uiLanguage")}
            />
            <LanguagePicker
              value={settings.language}
              onChange={(language) => void set("language", (s) => ({ ...s, language }))}
              error={error("language")}
            />
          </Card>

          <Card
            id={sectionAnchor("insertion")}
            title={m.settings.insertion.title}
            description={linux || macos ? m.settings.insertion.descLinux : m.settings.insertion.desc}
          >
            <ChoiceGroup
              legend={m.settings.insertion.legend}
              hideLegend
              name="insertion"
              value={wayland ? "paste" : settings.insertion}
              options={
                wayland
                  ? [{ value: "paste", label: insertion.labels.paste, description: insertion.descriptions.paste }]
                  : [
                      { value: "paste", label: insertion.labels.paste, description: insertion.descriptions.paste },
                      { value: "typing", label: insertion.labels.typing, description: insertion.descriptions.typing },
                    ]
              }
              onChange={(insertion) => void set("insertion", (s) => ({ ...s, insertion }))}
              error={error("insertion")}
            />
            {wayland ? <p className="hint">{m.settings.insertion.waylandNote}</p> : null}
          </Card>

          <Card id={sectionAnchor("destination")} title={m.settings.destination.title}>
            <ChoiceGroup
              legend={m.settings.destination.legend}
              name="insertionTarget"
              value={settings.insertionTarget}
              disabled={settings.alwaysKeepInSambler}
              description={
                settings.alwaysKeepInSambler
                  ? `${m.settings.destination.disabledPrefix}${insertion.passwordNever}`
                  : insertion.passwordNever
              }
              options={[
                {
                  value: "original-field",
                  label: insertion.targetLabels["original-field"],
                  description: insertion.targetDescriptions["original-field"],
                },
                {
                  value: "cursor-at-end",
                  label: insertion.targetLabels["cursor-at-end"],
                  description: insertion.targetDescriptions["cursor-at-end"],
                },
              ]}
              onChange={(insertionTarget) => void set("insertionTarget", (s) => ({ ...s, insertionTarget }))}
              error={error("insertionTarget")}
            />
            <Switch
              label={m.settings.destination.alwaysKeepLabel}
              description={m.settings.destination.alwaysKeepDesc}
              checked={settings.alwaysKeepInSambler}
              onChange={(alwaysKeepInSambler) => void set("alwaysKeepInSambler", (s) => ({ ...s, alwaysKeepInSambler }))}
              error={error("alwaysKeepInSambler")}
            />
          </Card>

          <Card
            id={sectionAnchor("indicator")}
            title={m.settings.indicator.title}
            description={m.settings.indicator.desc}
          >
            <Switch
              label={m.settings.indicator.soundLabel}
              description={m.settings.indicator.soundDesc}
              checked={settings.indicator.sound}
              onChange={(sound) => void set("indicator", (s) => ({ ...s, indicator: { ...s.indicator, sound } }))}
            />
            <IndicatorPositionField
              value={settings.indicator.position}
              onChange={(position) => void set("indicator", (s) => ({ ...s, indicator: { ...s.indicator, position } }))}
            />
            {error("indicator") ? <FieldError>{error("indicator")}</FieldError> : null}
          </Card>

          <Card
            id={sectionAnchor("recents")}
            title={m.settings.recents.title}
            description={
              macos ? m.settings.recents.descMacos : linux ? m.settings.recents.descLinux : m.settings.recents.desc
            }
          >
            <ChoiceGroup
              legend={m.settings.recents.durationLegend}
              name="draftMinutes"
              variant="segmented"
              value={settings.draftMinutes}
              options={[
                { value: 1, label: minutesText(1, locale) },
                { value: 5, label: minutesText(5, locale) },
                { value: 10, label: minutesText(10, locale) },
              ]}
              onChange={(draftMinutes) => void set("draftMinutes", (s) => ({ ...s, draftMinutes }))}
              error={error("draftMinutes")}
            />
            <ClearRecentsNow />
          </Card>

          <StartupCard />

          <AccessCard startOpen={section === "access"} nonce={nonce} />

          <PrivacyCard />
        </div>
      </div>
    </div>
  );
}

function LanguagePicker({
  value,
  onChange,
  error,
}: {
  value: Language;
  onChange: (language: Language) => void;
  error?: string;
}) {
  const locale = useLocale();
  const m = useMessages(SCREENS);
  const id = useId();
  const descId = `${id}-desc`;

  return (
    <div className="language-picker">
      <div className="language-picker__chips" role="group" aria-label={m.settings.language.quickGroupAria}>
        <span className="language-picker__chips-label">{m.settings.language.quickLabel}</span>
        {quickLanguages(locale).map((item) => {
          const active = value === item.id;
          return (
            <button
              key={item.id}
              type="button"
              className={active ? "language-picker__chip language-picker__chip--active" : "language-picker__chip"}
              aria-pressed={active}
              onClick={() => onChange(item.id)}
            >
              {item.label}
            </button>
          );
        })}
      </div>
      <Row
        label={m.settings.language.dictationLabel}
        htmlFor={id}
        description={languageDescription(value, locale)}
        descriptionId={descId}
      >
        <select
          id={id}
          className="select settings__select"
          value={value}
          aria-describedby={descId}
          onChange={(event) => onChange(event.currentTarget.value as Language)}
        >
          {LANGUAGE_GROUPS.map((group) => (
            <optgroup key={group.id} label={languageGroupLabel(group.id, locale)}>
              {LANGUAGES.filter((item) => item.group === group.id).map((item) => (
                <option key={item.id} value={item.id}>
                  {selectOptionLabel(item, locale)}
                </option>
              ))}
            </optgroup>
          ))}
        </select>
      </Row>
      {error ? <FieldError>{error}</FieldError> : null}
    </div>
  );
}

function IndicatorPositionField({
  value,
  onChange,
}: {
  value: IndicatorPosition;
  onChange: (position: IndicatorPosition) => void;
}) {
  const m = useMessages(SCREENS);
  const id = useId();
  const positions: { value: IndicatorPosition; label: string }[] = [
    { value: "bottom-center", label: m.settings.indicator.positionBottomCenter },
    { value: "top-center", label: m.settings.indicator.positionTopCenter },
    { value: "near-cursor", label: m.settings.indicator.positionNearCursor },
  ];
  return (
    <Row label={m.settings.indicator.positionLabel} htmlFor={id}>
      <select
        id={id}
        className="select settings__select"
        value={value}
        onChange={(event) => onChange(event.currentTarget.value as IndicatorPosition)}
      >
        {positions.map((position) => (
          <option key={position.value} value={position.value}>
            {position.label}
          </option>
        ))}
      </select>
    </Row>
  );
}

function ClearRecentsNow() {
  const locale = useLocale();
  const m = useMessages(SCREENS);
  const state = useUiState();
  const commands = useUiCommands();
  const announce = useAnnounce();
  const action = useAction();
  const any = state.recentCount > 0 || state.draft !== null;
  return (
    <div className="stack stack--tight">
      <Row
        label={any ? m.settings.recents.hasItems : m.settings.recents.empty}
        description={m.settings.recents.clearDesc}
      >
        <button
          type="button"
          className="btn btn--sm"
          disabled={!any}
          onClick={async () => {
            const result = await action.run(() => commands.clearDraft());
            if (result.ok) announce(announcement(m.settings.recents.clearedAnnouncement));
          }}
        >
          <Glyph name="trash" />
          {m.settings.recents.clearButton}
        </button>
      </Row>
      {action.error ? <FieldError>{commandErrorText(action.error, undefined, locale)}</FieldError> : null}
    </div>
  );
}

function AccessCard({ startOpen, nonce }: { startOpen: boolean; nonce?: number }) {
  const locale = useLocale();
  const m = useMessages(SCREENS);
  const { platform } = usePlatformInfo();
  const { status, loadFailed, clear, refresh } = useAccess();
  const announce = useAnnounce();
  const [editing, setEditing] = useState(false);
  const action = useAction();

  useEffect(() => {
    if (startOpen && status && !status.configured) setEditing(true);
  }, [startOpen, nonce, status]);

  return (
    <Card id={sectionAnchor("access")} title={m.settings.access.title} description={m.settings.access.desc}>
      {status ? (
        <AccessSummary status={status} />
      ) : loadFailed ? (
        <div className="btn-row">
          <FieldError>{m.settings.access.loadFailed}</FieldError>
          <button type="button" className="btn btn--sm" onClick={refresh}>
            {m.common.retry}
          </button>
        </div>
      ) : (
        <p className="muted">{m.common.loading}</p>
      )}
      {status?.source === "environment" ? (
        <p className="hint">
          {platform.os === "linux" || platform.os === "macos"
            ? m.settings.access.envHintLinux
            : m.settings.access.envHint}
        </p>
      ) : null}
      {status?.source === "builtin" ? <p className="hint">{m.settings.access.builtinHint}</p> : null}
      {editing ? (
        <AccessForm
          onSaved={() => setEditing(false)}
          onCancel={status?.configured ? () => setEditing(false) : undefined}
          submitLabel={status?.configured ? m.settings.access.submitReplace : m.settings.access.submitSave}
        />
      ) : status ? (
        <div className="btn-row">
          <button type="button" className="btn btn--sm" onClick={() => setEditing(true)}>
            <Glyph name="key" />
            {status.configured ? m.settings.access.editButton : m.settings.access.configureButton}
          </button>
          {status.configured && status.source !== "environment" && status.source !== "builtin" ? (
            <button
              type="button"
              className="btn btn--sm btn--ghost"
              onClick={async () => {
                const result = await action.run(clear);
                if (result.ok) announce(announcement(m.settings.access.clearedAnnouncement));
              }}
            >
              {m.settings.access.clearButton}
            </button>
          ) : null}
        </div>
      ) : null}
      {action.error ? <FieldError>{commandErrorText(action.error, undefined, locale)}</FieldError> : null}
    </Card>
  );
}

function PrivacyCard() {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const macos = platform.os === "macos";
  const m = useMessages(SCREENS);
  const state = useUiState();
  const { settings } = useSettings();
  const commands = useUiCommands();
  const nav = useNavigation();
  const announce = useAnnounce();
  const action = useAction();
  const consent = hasConsent(state.availability);

  return (
    <Card id={sectionAnchor("privacy")} title={m.settings.privacy.title}>
      <Switch
        label={m.settings.privacy.consentLabel}
        description={m.settings.privacy.consentDesc}
        checked={consent}
        onChange={async (enabled) => {
          const result = await action.run(() => commands.setConsent(enabled));
          if (result.ok) {
            announce(
              announcement(
                enabled ? m.settings.privacy.enabledAnnouncement : m.settings.privacy.disabledAnnouncement,
              ),
            );
          }
        }}
        error={action.error ? commandErrorText(action.error, undefined, locale) : undefined}
      />
      <div className="privacy-split">
        <div className="privacy-split__item privacy-split__item--sent">
          <h3 className="privacy-split__title">
            <Glyph name="globe" />
            {m.settings.privacy.sentTitle}
          </h3>
          <p>{m.settings.privacy.sentBody}</p>
        </div>
        <div className="privacy-split__item privacy-split__item--kept">
          <h3 className="privacy-split__title">
            <Glyph name="shield" />
            {macos ? m.settings.privacy.keptTitleMacos : m.settings.privacy.keptTitle}
          </h3>
          <p>{m.settings.privacy.keptBody}</p>
        </div>
      </div>
      <Row
        label={m.settings.privacy.historyLabel}
        description={
          settings?.history.enabled
            ? macos
              ? m.settings.privacy.historyEnabledDescMacos
              : m.settings.privacy.historyEnabledDesc
            : m.settings.privacy.historyDisabledDesc
        }
      >
        <button type="button" className="btn btn--sm" onClick={() => nav.go("history")}>
          {m.settings.privacy.manageHistoryButton}
        </button>
      </Row>
      <Row label={m.settings.privacy.tourLabel} description={m.settings.privacy.tourDesc}>
        <button type="button" className="btn btn--sm" onClick={() => nav.openFirstRun("consent")}>
          {m.settings.privacy.reviewTourButton}
        </button>
      </Row>
    </Card>
  );
}

/** « Démarrer avec Windows » goes through `set_launch_at_startup` (installed edition only). */
function StartupCard() {
  const locale = useLocale();
  const m = useMessages(SCREENS);
  const { platform } = usePlatformInfo();
  const bridge = useBridge();
  const { settings, applyLocal } = useSettings();
  const announce = useAnnounce();
  const action = useAction();
  const [portable, setPortable] = useState(false);
  if (!settings) return null;
  const linux = platform.os === "linux";
  const macos = platform.os === "macos";
  const nonWindows = linux || macos;

  const onChange = async (enabled: boolean) => {
    const result = await action.run(() => bridge.invoke("set_launch_at_startup", { enabled }));
    if (result.ok) {
      applyLocal((s) => ({ ...s, launchAtStartup: enabled }));
      announce(
        announcement(
          enabled
            ? nonWindows
              ? m.settings.startup.enabledAnnouncementLinux
              : m.settings.startup.enabledAnnouncement
            : nonWindows
              ? m.settings.startup.disabledAnnouncementLinux
              : m.settings.startup.disabledAnnouncement,
        ),
      );
    } else if (result.error.code === "portable") {
      setPortable(true);
    }
  };

  const error = portable
    ? macos
      ? m.settings.startup.portableErrorMacos
      : m.settings.startup.portableError
    : action.error
      ? commandErrorText(
          action.error,
          nonWindows ? m.settings.startup.fallbackErrorLinux : m.settings.startup.fallbackError,
          locale,
        )
      : undefined;

  return (
    <Card id={sectionAnchor("startup")} title={m.settings.startup.title}>
      <Switch
        label={macos ? m.settings.startup.labelMacos : linux ? m.settings.startup.labelLinux : m.settings.startup.label}
        description={macos ? m.settings.startup.descMacos : m.settings.startup.desc}
        checked={settings.launchAtStartup}
        disabled={portable}
        onChange={(enabled) => void onChange(enabled)}
        error={error}
      />
    </Card>
  );
}
