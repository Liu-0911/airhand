import { useEffect, useState } from "react";
import { api, type RemoteProxyStatus } from "../lib/api";
import { useT } from "../lib/i18n";
import { validServer } from "../lib/server-config";

type Mode = "direct" | "system" | "manual";
export function RemoteProxyPanel() {
  const t = useT();
  const settings = api.remoteProxy!;
  const [current, setCurrent] = useState<RemoteProxyStatus | null>(null);
  const [mode, setMode] = useState<Mode>("direct");
  const [address, setAddress] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    let active = true;
    settings.get().then(s => {
      if (!active) return;
      setCurrent(s);
      const m = s.choice === "system" || s.choice === "direct" ? s.choice : "manual";
      setMode(m);
      if (m === "manual") setAddress(s.choice);
    }, e => { if (active) setError(String(e)); });
    return () => { active = false; };
  }, [settings]);
  const choice = mode === "manual" ? address.trim().replace(/^socks5:\/\//i, "") : mode;
  const save = async () => {
    setBusy(true);
    setError("");
    try { setCurrent(await settings.set(choice)); }
    catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  };
  return <div className="sp-form">
    <label className="sp-field">
      <span className="am-label">{t("proxy.title")}</span>
      <select className="sp-input" value={mode} disabled={!current || busy} onChange={e => setMode(e.target.value as Mode)}>
        <option value="direct">{t("proxy.direct")}</option>
        <option value="system">{t("proxy.system")}</option>
        <option value="manual">{t("proxy.manual")}</option>
      </select>
    </label>
    {mode === "manual" && <label className="sp-field">
      <span className="am-label">{t("proxy.address")}</span>
      <input className="sp-input mono" value={address} placeholder="127.0.0.1:7890" spellCheck={false}
        disabled={busy} onChange={e => setAddress(e.target.value)} />
    </label>}
    {current && !current.error && <div role="status" className="am-hint">
      {t("proxy.route")} · {current.endpoint ? "SOCKS5 · " + current.endpoint : t("proxy.direct")}
    </div>}
    <div className="am-hint">{t("proxy.hint")}</div>
    {(error || current?.error) && <div role="alert" className="sp-invalid">{error || current?.error}</div>}
    <button className="chip-btn" onClick={() => void save()} disabled={!current || busy || (mode === "manual" && !validServer(choice))}>
      {t("proxy.apply")}
    </button>
  </div>;
}
