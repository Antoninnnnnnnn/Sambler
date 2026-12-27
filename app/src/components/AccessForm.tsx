// Rambler access entry. Values go once to `set_access` and are then dropped:
// they are never displayed back, logged or stored by the WebView.

import { useId, useState, type FormEvent } from "react";
import { announcement, useAnnounce } from "../a11y/announcer";
import { fmt, useLocale, useMessages } from "../i18n";
import { COMMON } from "../i18n/common";
import type { AccessStatus } from "../ipc/contract";
import { accessSourceText, commandErrorText } from "../labels/fr";
import { useAccess } from "../state/access";
import { usePlatformInfo } from "../state/platform";
import { useAction } from "../state/useAction";
import { FieldError } from "./controls";
import { Glyph } from "./Icon";
import "./AccessForm.css";

/** Default service address of the SDK, used when the field is left empty. */
export const DEFAULT_AUTHORITY = "speechs3proto2-pa.googleapis.com:443";

type FieldName = "apiKey" | "androidPackage" | "androidCert";

const EMPTY = { authority: "", apiKey: "", androidPackage: "", androidCert: "", remember: false };

const REQUIRED_SPECS: {
  name: FieldName;
  labelKey: "apiKeyLabel" | "androidPackageLabel" | "androidCertLabel";
  hintKey: "apiKeyHint" | "androidPackageHint" | "androidCertHint";
  secret: boolean;
}[] = [
  { name: "apiKey", labelKey: "apiKeyLabel", hintKey: "apiKeyHint", secret: true },
  { name: "androidPackage", labelKey: "androidPackageLabel", hintKey: "androidPackageHint", secret: false },
  { name: "androidCert", labelKey: "androidCertLabel", hintKey: "androidCertHint", secret: true },
];

interface Props {
  onSaved?: (status: AccessStatus) => void;
  onCancel?: () => void;
  submitLabel?: string;
}

export function AccessForm({ onSaved, onCancel, submitLabel }: Props) {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const linux = platform.os === "linux";
  const macos = platform.os === "macos";
  const m = useMessages(COMMON).access;
  const { status, save } = useAccess();
  const announce = useAnnounce();
  const [values, setValues] = useState(EMPTY);
  const [missing, setMissing] = useState<FieldName[]>([]);
  const action = useAction();
  const id = useId();
  const canRemember = status?.canRemember ?? false;
  const resolvedSubmitLabel = submitLabel === undefined ? m.submitDefault : submitLabel;

  const onSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (action.busy) return;
    const empty = REQUIRED_SPECS.filter((field) => !values[field.name].trim()).map((field) => field.name);
    setMissing(empty);
    if (empty.length > 0) {
      document.getElementById(`${id}-${empty[0]}`)?.focus();
      return;
    }
    const result = await action.run(() =>
      save({
        authority: values.authority.trim(),
        apiKey: values.apiKey.trim(),
        androidPackage: values.androidPackage.trim(),
        androidCert: values.androidCert.trim(),
        remember: canRemember && values.remember,
      }),
    );
    if (result.ok) {
      setValues(EMPTY);
      announce(announcement(m.savedAnnounce));
      onSaved?.(result.value);
    } else {
      announce(announcement(m.saveFailedAnnounce));
    }
  };

  const set = (name: keyof typeof EMPTY, value: string | boolean) =>
    setValues((current) => ({ ...current, [name]: value }));

  return (
    <form className="access-form" onSubmit={(event) => void onSubmit(event)} noValidate aria-describedby={`${id}-intro`}>
      <p id={`${id}-intro`} className="access-form__intro">
        <Glyph name="shield" />
        <span>{m.intro}</span>
      </p>
      {REQUIRED_SPECS.map((field) => {
        const invalid = missing.includes(field.name);
        return (
          <div className="field" key={field.name}>
            <label htmlFor={`${id}-${field.name}`} className="field__label">
              {m[field.labelKey]}
            </label>
            <input
              id={`${id}-${field.name}`}
              className="input"
              type={field.secret ? "password" : "text"}
              value={values[field.name]}
              onChange={(event) => set(field.name, event.currentTarget.value)}
              autoComplete="off"
              autoCapitalize="off"
              spellCheck={false}
              required
              aria-required="true"
              aria-invalid={invalid || undefined}
              aria-describedby={`${id}-${field.name}-hint${invalid ? ` ${id}-${field.name}-err` : ""}`}
            />
            <p id={`${id}-${field.name}-hint`} className="hint">
              {m[field.hintKey]}
            </p>
            {invalid ? <FieldError id={`${id}-${field.name}-err`}>{m.requiredError}</FieldError> : null}
          </div>
        );
      })}

      <details className="access-form__advanced">
        <summary>{m.advancedSummary}</summary>
        <div className="field">
          <label htmlFor={`${id}-authority`} className="field__label">
            {m.authorityLabel}
          </label>
          <input
            id={`${id}-authority`}
            className="input"
            type="text"
            inputMode="url"
            value={values.authority}
            placeholder={DEFAULT_AUTHORITY}
            onChange={(event) => set("authority", event.currentTarget.value)}
            autoComplete="off"
            autoCapitalize="off"
            spellCheck={false}
            aria-describedby={`${id}-authority-hint`}
          />
          <p id={`${id}-authority-hint`} className="hint">
            {fmt(m.authorityHint, { authority: DEFAULT_AUTHORITY })}
          </p>
        </div>
      </details>

      {canRemember ? (
        <div className="check-row">
          <input
            id={`${id}-remember`}
            type="checkbox"
            checked={values.remember}
            onChange={(event) => set("remember", event.currentTarget.checked)}
            aria-describedby={`${id}-remember-hint`}
          />
          <div>
            <label htmlFor={`${id}-remember`} className="field__label">
              {macos ? m.rememberLabelMacos : linux ? m.rememberLabelLinux : m.rememberLabel}
            </label>
            <p id={`${id}-remember-hint`} className="hint">
              {m.rememberHint}
            </p>
          </div>
        </div>
      ) : (
        <p className="hint">{m.portableHint}</p>
      )}

      {action.error ? (
        <FieldError>{commandErrorText(action.error, m.saveErrorFallback, locale)}</FieldError>
      ) : null}

      <div className="btn-row">
        <button type="submit" className="btn btn--primary" aria-disabled={action.busy || undefined}>
          {action.busy ? m.saving : resolvedSubmitLabel}
        </button>
        {onCancel ? (
          <button type="button" className="btn btn--ghost" onClick={onCancel}>
            {m.cancel}
          </button>
        ) : null}
      </div>
    </form>
  );
}

/** Configured / source / address, never a secret. */
export function AccessSummary({ status }: { status: AccessStatus }) {
  const locale = useLocale();
  const { platform } = usePlatformInfo();
  const m = useMessages(COMMON).access;
  return (
    <dl className="access-summary" data-testid="access-summary">
      <div>
        <dt>{m.summaryState}</dt>
        <dd className={status.configured ? "access-summary__state access-summary__state--ok" : "access-summary__state"}>
          <Glyph name={status.configured ? "check" : "key"} />
          {status.configured ? m.summaryConfigured : m.summaryNotConfigured}
        </dd>
      </div>
      {status.configured ? (
        <>
          <div>
            <dt>{m.summarySource}</dt>
            <dd>{accessSourceText(status.source, locale, platform.os)}</dd>
          </div>
          <div>
            <dt>{m.summaryAuthority}</dt>
            <dd className="access-summary__mono">
              {status.authority || fmt(m.summaryAuthorityDefault, { authority: DEFAULT_AUTHORITY })}
            </dd>
          </div>
        </>
      ) : null}
    </dl>
  );
}
