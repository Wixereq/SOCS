import { StrictMode, useEffect, useState, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { argbFromHex, hexFromArgb, Hct, MaterialDynamicColors, SchemeTonalSpot } from "@material/material-color-utilities";
import "@fontsource-variable/roboto/wght.css";
import { glyphs } from "./assets/icons";
import { ClipView, Thumbnail, type Clip } from "./player";
import { Select } from "./select";
import { ColorPicker } from "./color";
import { ShortcutRecorder } from "./shortcut";
import "./style.css";

type Source = "monitor" | "window";
type Codec = "h264" | "hevc" | "av1";
type Choice = { id: string; label: string };
type Settings = {
  microphone: boolean;
  source: Source; capture_target: string | null; audio: boolean; desktop_audio: boolean; codec: Codec;
  encoder: { name: string; adapter: string } | null; max_height: number; fps: number;
  bitrate_mbps: number; replay_seconds: number; replay_mib: number; clips: string;
  dark: boolean; seed_color: string;
};
type Status = {
  state: "idle" | "starting" | "recording" | "stopping" | "error";
  source: Source | null;
  replay_ms: number; replay_bytes: number; encoder: string | null; adapter: string | null;
  frame_path: string | null; shortcut: string; audio: string; message: string | null;
  can_configure_shortcut: boolean; can_change_shortcut: boolean;
  audio_target: string | null; saving: boolean; app_audio_picker: boolean; desktop_audio: boolean; audio_notice: string | null;
  microphone: string; microphone_notice: string | null;
};
const tabIcons = {
  Dashboard: "dashboard",
  Capture: "desktop_windows",
  Library: "video_library",
  Settings: "tune",
} as const;
type Tab = keyof typeof tabIcons;
const settingsSections = ["Quality", "Audio", "Appearance"] as const;
type SettingsSection = (typeof settingsSections)[number];
const initialTheme = "#b3a5ff";

const colors = {
  primary: MaterialDynamicColors.primary, onPrimary: MaterialDynamicColors.onPrimary,
  primaryContainer: MaterialDynamicColors.primaryContainer, onPrimaryContainer: MaterialDynamicColors.onPrimaryContainer,
  secondaryContainer: MaterialDynamicColors.secondaryContainer, onSecondaryContainer: MaterialDynamicColors.onSecondaryContainer,
  shadow: MaterialDynamicColors.shadow,
  surface: MaterialDynamicColors.surface, onSurface: MaterialDynamicColors.onSurface,
  surfaceContainer: MaterialDynamicColors.surfaceContainer,
  surfaceContainerLow: MaterialDynamicColors.surfaceContainerLow,
  surfaceContainerHigh: MaterialDynamicColors.surfaceContainerHigh,
  surfaceContainerHighest: MaterialDynamicColors.surfaceContainerHighest,
  onSurfaceVariant: MaterialDynamicColors.onSurfaceVariant, outline: MaterialDynamicColors.outline,
  outlineVariant: MaterialDynamicColors.outlineVariant, error: MaterialDynamicColors.error,
};
function theme(seed: string, dark: boolean) {
  const scheme = new SchemeTonalSpot(Hct.fromInt(argbFromHex(seed)), dark, 0);
  for (const [name, color] of Object.entries(colors)) {
    document.documentElement.style.setProperty(`--${name.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`,
      hexFromArgb(color.getArgb(scheme)));
  }
  document.documentElement.style.colorScheme = dark ? "dark" : "light";
}
theme(initialTheme, true);

const call = <T,>(command: string, args?: unknown) =>
  invoke<T>("recorder", { command: { command, args } });

export function Icon({ name }: { name: string }) {
  return <span aria-hidden="true" className="material-symbols-rounded">{glyphs[name]}</span>;
}
function Row({ label, children }: { label: string; children: ReactNode }) {
  return <label className="field">{label}{children}</label>;
}
function NumberField({ label, value, min, max, change }: {
  label: string; value: number; min: number; max: number; change: (value: number) => void;
}) {
  return <Row label={label}><input type="number" value={Number.isNaN(value) ? "" : value}
    min={min} max={max} required onChange={(event) => change(event.currentTarget.valueAsNumber)} /></Row>;
}

function App() {
  const [tab, setTab] = useState<Tab>("Dashboard");
  const [settingsSection, setSettingsSection] = useState<SettingsSection>("Quality");
  const [settings, setSettings] = useState<Settings>();
  const [status, setStatus] = useState<Status>();
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const [dirty, setDirty] = useState(false);
  const [encoders, setEncoders] = useState<Choice[]>([]);
  const [sources, setSources] = useState<Choice[]>([]);
  const [audioSources, setAudioSources] = useState<Choice[]>([]);
  const [clips, setClips] = useState<Clip[]>([]);
  const [selected, setSelected] = useState<Clip>();
  const [refresh, setRefresh] = useState(0);
  const [launcherInstalled, setLauncherInstalled] = useState<boolean | null>(null);
  const [launcherBusy, setLauncherBusy] = useState(false);

  const update = <K extends keyof Settings>(key: K, value: Settings[K]) => {
    setSettings((current) => current && ({ ...current, [key]: value }));
    setDirty(true);
  };
  const error = (value: unknown) => setNotice(String(value));
  const refreshStatus = () => call<Status>("status").then(setStatus).catch(() => setStatus(undefined));
  const reloadClips = () => invoke<Clip[]>("clips").then(setClips).catch(error);
  const activeSource = status?.state === "recording" ? status.source : settings?.source;
  const desktopAudio = status?.state === "recording" ? status.desktop_audio : settings?.desktop_audio;
  const showAppAudioPicker = status?.app_audio_picker && activeSource === "window" && !desktopAudio;
  const activeSettings = tab === "Settings" ? settingsSection : null;

  useEffect(() => {
    void invoke<Settings>("initial_settings").then(setSettings).catch(error);
    void invoke("launch_engine").then(refreshStatus).catch(error);
    const interval = window.setInterval(() => { if (!document.hidden) void refreshStatus(); }, 900);
    const activity = listen<{ Ok?: string; Err?: string }>("tray-save", ({ payload }) => {
      setNotice(payload.Err ?? (payload.Ok ? `Saved ${payload.Ok}` : "Replay saved"));
      setRefresh((value) => value + 1);
    });
    return () => { window.clearInterval(interval); void activity.then((unlisten) => unlisten()); };
  }, []);
  useEffect(() => {
    if (settings) theme(settings.seed_color, settings.dark);
  }, [settings?.seed_color, settings?.dark]);
  useEffect(() => {
    let current = true;
    if (activeSettings === "Quality" && settings) {
      setEncoders([]);
      void call<Choice[]>("encoders", settings.codec).then((list) => { if (current) setEncoders(list); }).catch(error);
    }
    if (tab === "Capture" && settings) {
      setSources([]);
      void call<Choice[]>("sources", settings.source).then((list) => { if (current) setSources(list); }).catch(error);
    }
    return () => { current = false; };
  }, [tab, activeSettings, settings?.codec, settings?.source]);
  useEffect(() => {
    if (activeSettings === "Audio" && showAppAudioPicker) {
      void call<Choice[]>("audio_targets").then(setAudioSources).catch(error);
    }
    if (tab === "Library") void reloadClips();
  }, [tab, activeSettings, refresh, showAppAudioPicker]);
  useEffect(() => {
    if (activeSettings !== "Appearance") return;
    let active = true;
    void invoke<boolean | null>("launcher_installed").then((value) => {
      if (active) setLauncherInstalled(value);
    }).catch((failure) => {
      if (active) error(failure);
    });
    return () => { active = false; };
  }, [activeSettings]);

  async function changeLauncher() {
    if (launcherInstalled === null) return;
    setLauncherBusy(true);
    setNotice("");
    try {
      setLauncherInstalled(await invoke<boolean>("set_launcher_installed", { enabled: !launcherInstalled }));
    } catch (failure) { error(failure); }
    finally { setLauncherBusy(false); }
  }

  async function apply() {
    if (!settings) return;
    await call("update_settings", settings);
    setDirty(false);
  }
  async function changeShortcut(shortcut: string) {
    setNotice("");
    try {
      await call<string>("set_shortcut", shortcut);
      await refreshStatus();
    } catch (failure) { error(failure); }
  }

  async function action(command: string) {
    setBusy(command);
    setNotice("");
    try {
      if (command === "start") {
        await invoke("launch_engine");
        if (dirty) await apply();
      }
      const result = await call<string | null>(command);
      if (command === "save") {
        setNotice(`Saved ${result?.split(/[\\/]/).pop()}`);
        setRefresh((value) => value + 1);
      }
    } catch (reason) { error(reason); }
    finally { setBusy(""); void refreshStatus(); }
  }

  const recording = status?.state === "recording";
  const transitioning = status?.state === "starting" || status?.state === "stopping";
  const replay = (status?.replay_ms ?? 0) / 1000;
  const percentage = Math.min(100, 100 * replay / (settings?.replay_seconds || 30));
  const stateLabel = recording ? "Recording" : transitioning ? (status.state === "starting" ? "Opening capture" : "Stopping") : status?.state === "error" ? "Capture stopped" : "Idle";

  return <div className="shell">
    <aside className="rail">
      <div className="identity"><div className="logo"><Icon name="replay" /></div><strong>SOCS</strong></div>
      <nav aria-label="Sections">{(Object.keys(tabIcons) as Tab[]).map((item) =>
        <button key={item} className={`nav${tab === item ? " selected" : ""}${item === "Settings" ? " nav-bottom" : ""}`}
          aria-current={tab === item ? "page" : undefined}
          onClick={() => { setTab(item); setSelected(undefined); }}><Icon name={tabIcons[item]} />{item}</button>
      )}</nav>
    </aside>
    <main>
      <header className="top"><div className="heading"><Icon name={tabIcons[tab]} /><h1>{tab}</h1></div>
        {tab !== "Dashboard" && <button className="tonal" disabled={Boolean(busy) || !replay}
          onClick={() => void action("save")}><Icon name="download" /> Save replay</button>}
      </header>
      <div className="content">
        {notice && <div className="notice" role="status"><Icon name="info" /><span>{notice}</span>
          <button className="icon-button" aria-label="Dismiss message" onClick={() => setNotice("")}><Icon name="close" /></button></div>}
        {status?.audio_notice && <div className="notice" role="status"><Icon name="info" /><span>{status.audio_notice}</span></div>}
        {status?.microphone_notice && <div className="notice" role="status"><Icon name="info" /><span>{status.microphone_notice}</span></div>}
        {tab === "Dashboard" && <>
          <section className="recorder">
            <div className="recorder-top"><div className="record-icon"><Icon name={recording ? "fiber_manual_record" : "videocam"} /></div>
              <span className={recording ? "state live" : "state"}><i />{stateLabel}</span></div>
            <h2>Replay buffer</h2>
            <div className="time"><strong>{replay.toFixed(1)}<small> s</small></strong><span> / {settings?.replay_seconds ?? 30} s</span></div>
            <progress aria-label="Buffered replay" max={100} value={percentage} />
            <div className="recorder-bottom">
              <span>{formatBytes(status?.replay_bytes ?? 0)} / {settings?.replay_mib ?? 256} MiB</span>
              <div className="actions">
                {recording || status?.state === "starting" || status?.state === "stopping"
                  ? <button className="outlined" disabled={Boolean(busy) || status?.state === "stopping"} onClick={() => void action("stop")}><Icon name="stop_circle" /> Stop</button>
                  : <button className="outlined" disabled={Boolean(busy) || status?.saving || !settings}
                    onClick={() => void action("start")}><Icon name="play_arrow" /> Start recording</button>}
                <button className="primary" disabled={!replay || Boolean(busy) || status?.saving}
                  onClick={() => void action("save")}><Icon name="download" />{busy === "save" || status?.saving ? "Saving…" : "Save replay"}</button>
              </div>
            </div>
          </section>
          {status?.message && <div className="notice" role="status"><Icon name="info" /><span>{status.message}</span></div>}
          <div className="metrics">
            <article><Icon name="desktop_windows" /><h3>Capture</h3><span>{activeSource === "window" ? "Application window" : "Full monitor"}</span></article>
            <article><Icon name="memory" /><h3>Encoder</h3><span>{status?.encoder ?? "Available when recording"}</span>{status?.frame_path && <small>{status.frame_path}</small>}</article>
            <article><Icon name="keyboard" /><h3>Replay shortcut</h3><span>{status?.shortcut ?? "Engine idle"}</span>
              {status?.can_configure_shortcut && <button className="outlined shortcut-settings" disabled={Boolean(busy)}
                onClick={() => void action("configure_shortcut")}>Customize</button>}
              {status?.can_change_shortcut && <ShortcutRecorder disabled={Boolean(busy)} record={changeShortcut} />}
            </article>
          </div>
        </>}
        {tab === "Settings" && <div className="segments settings-sections" role="group" aria-label="Settings sections">
          {settingsSections.map((section) => <button key={section} type="button" aria-pressed={section === settingsSection}
            className={section === settingsSection ? "tonal active" : "outlined"}
            onClick={() => setSettingsSection(section)}>{section}</button>)}
        </div>}
        {settings && (tab === "Capture" || tab === "Settings") &&
          <form onSubmit={(event) => { event.preventDefault(); void apply().catch(error); }}>
            {tab === "Capture" && <section className="panel">
              <h2>Capture source</h2>
              <div className="segments">
                {(["monitor", "window"] as const).map((source) => <button key={source} type="button" className={source === settings.source ? "tonal active" : "outlined"}
                  onClick={() => { update("source", source); update("capture_target", null); }}>
                  <Icon name={source === "monitor" ? "monitor" : "web_asset"} />{source === "monitor" ? "Full monitor" : "Specific window"}</button>)}
              </div>
              {sources.length > 0 ? <Select label="Source" value={settings.capture_target ?? ""}
                onChange={(value) => update("capture_target", value || null)}
                options={[{ value: "", label: "Select a source" }, ...sources.map((source) => ({ value: source.id, label: source.label }))]} /> : <p>The desktop will ask you to confirm the source when you start recording.</p>}
              <Row label="Clip folder"><div className="folder"><input value={settings.clips} onChange={(event) => update("clips", event.currentTarget.value)} />
                <button className="outlined" type="button" onClick={() => void open({ directory: true, defaultPath: settings.clips })
                  .then((directory) => { if (directory) update("clips", directory); }).catch(error)}><Icon name="folder_open" /> Browse</button></div></Row>
            </section>}
            {activeSettings === "Audio" && <section className="panel">
              <h2>Audio capture</h2>
              <label className="toggle"><input type="checkbox" checked={settings.audio} onChange={(event) => update("audio", event.currentTarget.checked)} />
                {settings.source === "window" && !settings.desktop_audio ? "Capture application audio" : "Capture system audio"}</label>
              {settings.source === "window" && <label className="toggle"><input type="checkbox" checked={settings.desktop_audio}
                disabled={!settings.audio} onChange={(event) => update("desktop_audio", event.currentTarget.checked)} />
                Record all desktop audio, not only the captured window</label>}
              <p>Current audio status: {status?.audio ?? "off"}</p>
              <label className="toggle"><input type="checkbox" checked={settings.microphone}
                onChange={(event) => update("microphone", event.currentTarget.checked)} /> Capture microphone</label>
              <p>Uses your system’s default input device. Current microphone status: {status?.microphone ?? "off"}</p>
              {showAppAudioPicker && <><div className="folder"><Select label="Application audio stream"
                disabled={!recording || status?.audio === "off"} value={status?.audio_target ?? ""}
                onChange={(value) => void call("set_audio_target", value || null).then(refreshStatus).catch(error)}
                options={[{ value: "", label: "No stream selected" },
                  ...(status?.audio_target && !audioSources.some((source) => source.id === status.audio_target)
                    ? [{ value: status.audio_target, label: "Previously selected stream" }] : []),
                  ...audioSources.map((source) => ({ value: source.id, label: source.label }))]} /><button type="button" className="outlined" onClick={() => setRefresh((value) => value + 1)}><Icon name="refresh" /> Refresh</button></div>
                <p>On Linux, start the window capture, play sound in that app, then select its stream here.</p></>}
            </section>}
            {activeSettings === "Quality" && <section className="panel">
              <h2>Recording quality</h2>
              <div className="fields">
                <Select label="Video codec" value={settings.codec}
                  onChange={(value) => { update("codec", value as Codec); update("encoder", null); }}
                  options={[{ value: "h264", label: "H.264" }, { value: "hevc", label: "HEVC" }, { value: "av1", label: "AV1" }]} />
                <Select label="Encoder and adapter" value={settings.encoder ? `${settings.encoder.name}|${settings.encoder.adapter}` : ""}
                  onChange={(value) => {
                    const [name, adapter] = value.split("|");
                    update("encoder", name ? { name, adapter } : null);
                  }}
                  options={[{ value: "", label: "Automatic" },
                    ...(settings.encoder && !encoders.some((entry) => entry.id === `${settings.encoder?.name}|${settings.encoder?.adapter}`)
                      ? [{ value: `${settings.encoder.name}|${settings.encoder.adapter}`, label: `${settings.encoder.name} · ${settings.encoder.adapter}` }] : []),
                    ...encoders.map((encoder) => ({ value: encoder.id, label: encoder.label }))]} />
                <NumberField label="Maximum height (px)" value={settings.max_height} min={144} max={4320} change={(value) => update("max_height", value)} />
                <NumberField label="Frame rate (fps)" value={settings.fps} min={1} max={144} change={(value) => update("fps", value)} />
                <NumberField label="Video bitrate (Mbps)" value={settings.bitrate_mbps} min={1} max={200} change={(value) => update("bitrate_mbps", value)} />
              </div>
              <h2>Replay limits</h2>
              <div className="fields">
                <NumberField label="Duration (seconds)" value={settings.replay_seconds} min={2} max={900} change={(value) => update("replay_seconds", value)} />
                <NumberField label="Memory budget (MiB)" value={settings.replay_mib} min={8} max={2048} change={(value) => update("replay_mib", value)} />
              </div>
            </section>}
            {activeSettings === "Appearance" && <section className="panel">
              <h2>Theme</h2>
              <div className="segments">
                <button type="button" className={settings.dark ? "outlined" : "tonal active"} onClick={() => update("dark", false)}><Icon name="light_mode" /> Light</button>
                <button type="button" className={settings.dark ? "tonal active" : "outlined"} onClick={() => update("dark", true)}><Icon name="dark_mode" /> Dark</button>
              </div>
              <ColorPicker label="Seed color" value={settings.seed_color} onChange={(value) => update("seed_color", value)} />
            </section>}
            {activeSettings === "Appearance" && launcherInstalled !== null && <section className="panel launcher-panel">
              <h2>Application menu shortcut</h2>
              <div><button type="button" className="outlined" disabled={launcherBusy} onClick={() => void changeLauncher()}>
                {launcherInstalled ? "Remove from application menu" : "Add to application menu"}
              </button></div>
            </section>}
            <div className="form-footer">{recording && activeSettings !== "Appearance" && <span>Capture settings apply on the next start.</span>}
              <button className="primary" disabled={!dirty} type="submit"><Icon name="check" /> Apply settings</button></div>
          </form>}
        {tab === "Library" && (selected ? <ClipView clip={selected} close={() => setSelected(undefined)} /> :
          clips.length ? <div className="clips">{clips.map((clip) => <button key={clip.name} className="clip" onClick={() => setSelected(clip)}>
            <Thumbnail name={clip.name} /><strong>{clip.name}</strong>
            <small>{(clip.duration_ms / 1000).toFixed(1)} s · {clip.width} × {clip.height} · {clip.codec.toUpperCase()} · {formatBytes(clip.size)}</small>
          </button>)}</div> : <div className="empty"><Icon name="video_library" /><h2>No saved clips</h2><p>Saved replays appear here.</p></div>)}
      </div>
    </main>
  </div>;
}

function formatBytes(bytes: number) { return `${(bytes / 1048576).toFixed(bytes === 0 ? 0 : 1)} MiB`; }

createRoot(document.getElementById("root")!).render(<StrictMode><App /></StrictMode>);
