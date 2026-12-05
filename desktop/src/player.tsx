import { useEffect, useRef, useState, type PointerEvent } from "react";
import { invoke } from "@tauri-apps/api/core";

export type Clip = { name: string; size: number; duration_ms: number; codec: string; width: number; height: number };
type Frame = { at: number; width: number; height: number; rgba: Uint8ClampedArray<ArrayBuffer> };
let playbackId = 0;

function picture(bytes: ArrayBuffer): Frame {
  const header = new DataView(bytes);
  return { at: header.getUint32(4, true), width: header.getUint32(8, true), height: header.getUint32(12, true),
    rgba: new Uint8ClampedArray(bytes, 16) };
}

function draw(canvas: HTMLCanvasElement | null, frame: Frame) {
  if (!canvas) return;
  if (canvas.width !== frame.width || canvas.height !== frame.height) {
    canvas.width = frame.width;
    canvas.height = frame.height;
  }
  canvas.getContext("2d", { alpha: false })?.putImageData(new ImageData(frame.rgba, frame.width, frame.height), 0, 0);
}

export function Thumbnail({ name }: { name: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    let alive = true;
    const element = canvas.current;
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) return;
      observer.disconnect();
      void invoke<ArrayBuffer>("thumbnail", { name }).then((bytes) => {
        if (alive) draw(canvas.current, picture(bytes));
      }).catch(() => {});
    });
    if (element) observer.observe(element);
    return () => { alive = false; observer.disconnect(); };
  }, [name]);
  return <canvas ref={canvas} aria-hidden="true" className="thumbnail" />;
}

export function ClipView({ clip, close }: { clip: Clip; close: () => void }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const clock = useRef<AudioContext | null>(null);
  const playhead = useRef(0);
  const [position, setPosition] = useState(0);
  const [playing, setPlaying] = useState(false);
  const [seek, setSeek] = useState(0);
  const [failure, setFailure] = useState("");
  const [notice, setNotice] = useState("");
  const seekPending = useRef<number | null>(null);

  useEffect(() => {
    let alive = true;
    void invoke<ArrayBuffer>("thumbnail", { name: clip.name }).then((bytes) => {
      if (alive && playhead.current === 0) draw(canvas.current, picture(bytes));
    }).catch(() => {});
    function hidden() { if (document.hidden) setPlaying(false); }
    document.addEventListener("visibilitychange", hidden);
    return () => {
      alive = false;
      document.removeEventListener("visibilitychange", hidden);
      void clock.current?.close();
      clock.current = null;
    };
  }, [clip.name]);

  useEffect(() => {
    if (!playing) return;
    const audio = clock.current;
    const now = () => audio ? audio.currentTime : performance.now() / 1000;
    const id = ++playbackId;
    let alive = true;
    let ended = false;
    let origin: number | undefined;
    let timer = 0;
    let busy = false;
    let lastUpdate = 0;
    let audioUntil = 0;
    const frames: Frame[] = [];
    const sources = new Set<AudioBufferSourceNode>();
    const canvasWidth = canvas.current?.getBoundingClientRect().width || 960;
    const width = Math.min(Math.ceil(canvasWidth * window.devicePixelRatio), 2560);
    async function read() {
      if (busy || ended || !alive || frames.length >= 5 || audioUntil - now() > 0.18) return;
      busy = true;
      try {
        for (let n = 0; n < 8 && alive && frames.length < 5; n++) {
          const bytes = await invoke<ArrayBuffer>("next_sample", { id });
          if (!alive || !bytes.byteLength) break;
          if (bytes.byteLength === 1) { ended = true; break; }
          const header = new DataView(bytes);
          const timestamp = header.getUint32(4, true);
          origin ??= now() + 0.10 - seek / 1000;
          if (header.getUint32(0, true) === 1) {
            frames.push(picture(bytes));
          } else if (audio) {
            const pcm = new Float32Array(bytes, 16);
            const buffer = audio.createBuffer(2, pcm.length / 2, header.getUint32(8, true));
            const left = buffer.getChannelData(0);
            const right = buffer.getChannelData(1);
            for (let i = 0; i < left.length; i++) { left[i] = pcm[2 * i]; right[i] = pcm[2 * i + 1]; }
            const node = audio.createBufferSource();
            const start = origin + timestamp / 1000;
            const elapsed = Math.max(0, audio.currentTime - start);
            if (elapsed < buffer.duration) {
              node.buffer = buffer;
              node.connect(audio.destination);
              node.onended = () => { sources.delete(node); node.disconnect(); };
              sources.add(node);
              node.start(Math.max(start, audio.currentTime), elapsed);
              audioUntil = Math.max(audioUntil, start + buffer.duration);
            }
          }
        }
      } catch (error) {
        if (alive) { setFailure(String(error)); setPlaying(false); }
      } finally { busy = false; }
    }

    function tick() {
      if (!alive) return;
      if (origin !== undefined) {
        const at = Math.max(seek, (now() - origin) * 1000);
        let frame: Frame | undefined;
        while (frames[0] && frames[0].at <= at) frame = frames.shift();
        if (frame) draw(canvas.current, frame);
        playhead.current = Math.min(clip.duration_ms, at);
        if (at - lastUpdate > 45) {
          lastUpdate = at;
          setPosition(playhead.current);
        }
      }
      if (ended && frames.length === 0 && sources.size === 0) {
        setPlaying(false);
        setPosition(clip.duration_ms);
        playhead.current = clip.duration_ms;
        return;
      }
      void read();
      timer = requestAnimationFrame(tick);
    }
    void invoke("play", { name: clip.name, startMs: seek, width, id }).then(() => {
      if (alive) timer = requestAnimationFrame(tick);
      else void invoke("close_player", { id });
    }).catch((error) => { if (alive) { setFailure(String(error)); setPlaying(false); } });
    return () => {
      alive = false;
      cancelAnimationFrame(timer);
      for (const source of sources) { source.stop(); source.disconnect(); }
      void invoke("close_player", { id });
    };
  }, [clip.name, clip.duration_ms, seek, playing]);

  async function startAudio(): Promise<AudioContext | null> {
    if (clock.current?.state === "running") return clock.current;
    try {
      const context = clock.current ?? new AudioContext();
      clock.current = context;
      // WebKitGTK can leave resume() pending forever when GStreamer has no usable audio sink.
      await Promise.race([context.resume(), new Promise((_, reject) =>
        setTimeout(() => reject(new Error("timed out opening the audio device")), 2000))]);
      if (context.state !== "running") throw new Error(`audio device is ${context.state}`);
      setNotice("");
      return context;
    } catch (error) {
      void clock.current?.close().catch(() => {});
      clock.current = null;
      setNotice(`Audio output is unavailable (${error instanceof Error ? error.message : String(error)}); playing without sound.`);
      return null;
    }
  }

  async function toggle() {
    if (playing) { setPlaying(false); return; }
    setFailure("");
    await startAudio();
    setSeek(Math.floor(playhead.current >= clip.duration_ms ? 0 : playhead.current));
    setPlaying(true);
  }
  function finishSeek(event: PointerEvent<HTMLInputElement>) {
    const target = Number(event.currentTarget.value);
    seekPending.current = null;
    playhead.current = target;
    setSeek(target);
  }

  return <section className="panel player">
    <div className="player-title"><button className="outlined" onClick={close}>Back to clips</button><h2>{clip.name}</h2></div>
    <canvas ref={canvas} className="playback" aria-label="Clip playback" />
    {failure && <p className="error" role="status">{failure}</p>}
    {notice && !failure && <p role="status">{notice}</p>}
    <div className="player-controls">
      <button className="primary" onClick={() => void toggle()}>{playing ? "Pause" : "Play"}</button>
      <input type="range" min={0} max={Math.max(1, clip.duration_ms)} step={10} value={position} aria-label="Clip position"
        onPointerDown={(event) => { seekPending.current = Number(event.currentTarget.value); }}
        onPointerUp={finishSeek}
        onChange={(event) => {
          const target = Number(event.currentTarget.value);
          setPosition(target);
          if (seekPending.current === null) { playhead.current = target; setSeek(target); }
        }} />
      <span>{(position / 1000).toFixed(1)} / {(clip.duration_ms / 1000).toFixed(1)} s</span>
    </div>
  </section>;
}
