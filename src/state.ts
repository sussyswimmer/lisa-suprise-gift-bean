import { ClaudeEvent, BeanState } from "./types";
import { ActivityFrequency } from "./activity";
import { ChatActivity, updateChats } from "./chats";

export type BeanSize = "small" | "medium" | "large";

export interface BeanPrefs {
  soundEnabled: boolean;
  showContent: boolean;
  paused: boolean;
  welcomeShown: boolean;
  photoMode: boolean;
  currentNote: string;
  manualMessage: string;
  lastCompletedAt: string;
  lastEventKey: string | null;
  /** Idle activities switched off in Settings. */
  disabledActivities: string[];
  activityFrequency: ActivityFrequency;
  beanSize: BeanSize;
  /** How big the status boxes above Bean's head are. */
  bubbleSize: BeanSize;
  alwaysOnTop: boolean;
  showBubble: boolean;
  /** Completion chime volume, 0 to 100. */
  soundVolume: number;
  /** Jump when Claude finishes; otherwise Bean just goes back to idling. */
  celebrateCompletions: boolean;
  /** Alert when Claude needs you; otherwise Bean stays calm. */
  alertOnAttention: boolean;
}

export interface CompanionState {
  beanState: BeanState;
  statusText: string;
  source: "chat" | "cowork" | "claude_code" | "system";
  session: string | null;
  muted: boolean;
  paused: boolean;
  unavailable: boolean;
  /** Why monitoring is unavailable, e.g. "permission_denied". */
  unavailableReason: string | null;
  /** The latest update that arrived during a celebration, applied after it. */
  heldEvent: ClaudeEvent | null;
  preferences: BeanPrefs;
  lastStatusTs: string | null;
  preview: string | null;
  /** Chats and Claude Code sessions Bean is following, for her bubbles. */
  chats: ChatActivity[];
}

const defaultPrefs: BeanPrefs = {
  soundEnabled: false,
  showContent: false,
  paused: false,
  photoMode: false,
  welcomeShown: false,
  currentNote: "I’m here. Keep typing—Bean is watching.",
  manualMessage: "Official Bean report: you are very loved.",
  lastCompletedAt: "",
  lastEventKey: null,
  disabledActivities: [],
  activityFrequency: "normal",
  beanSize: "medium",
  bubbleSize: "medium",
  alwaysOnTop: true,
  showBubble: true,
  soundVolume: 60,
  celebrateCompletions: true,
  alertOnAttention: true,
};

/** Preferences a person changes in Settings (not Bean's own bookkeeping). */
export const SETTINGS_KEYS = [
  "soundEnabled",
  "showContent",
  "paused",
  "disabledActivities",
  "activityFrequency",
  "beanSize",
  "bubbleSize",
  "alwaysOnTop",
  "showBubble",
  "soundVolume",
  "celebrateCompletions",
  "alertOnAttention",
] as const satisfies readonly (keyof BeanPrefs)[];

export type SettingsPatch = Partial<
  Pick<BeanPrefs, (typeof SETTINGS_KEYS)[number]>
>;

export const defaultPreferences: BeanPrefs = defaultPrefs;

export const initialState: CompanionState = {
  beanState: "sleepy",
  statusText: "Waiting for chat focus",
  source: "system",
  session: null,
  muted: true,
  paused: false,
  unavailable: false,
  unavailableReason: null,
  heldEvent: null,
  preferences: defaultPrefs,
  lastStatusTs: null,
  preview: null,
  chats: [],
};

type Action =
  | { type: "claudeEvent"; event: ClaudeEvent }
  | {
      type: "setBean";
      state: BeanState;
      statusText: string;
      source?: "chat" | "cowork" | "claude_code" | "system";
      session?: string | null;
      preview?: string | null;
    }
  | { type: "setPaused"; paused: boolean }
  | { type: "setShowContent"; value: boolean }
  | { type: "setUnavailable"; unavailable: boolean; reason?: string }
  | { type: "setCurrentNote"; value: string }
  | { type: "setManualMessage"; value: string }
  | { type: "setSound"; soundEnabled: boolean }
  | { type: "setPhotoMode"; photoMode: boolean }
  | { type: "setWelcomeShown" }
  | { type: "loadPrefs"; prefs: unknown }
  | { type: "patchPrefs"; patch: SettingsPatch }
  | { type: "resetSettings" }
  | { type: "releaseHeld" }
  | { type: "resetForSession" };

export function reducer(state: CompanionState, action: Action): CompanionState {
  switch (action.type) {
    case "claudeEvent": {
      // Ignored events (paused, duplicate, out of order) leave chats alone too.
      const next = nextStateFromEvent(action.event, state);
      if (next === state) return state;
      return { ...next, chats: updateChats(state.chats, action.event) };
    }
    case "setBean":
      return {
        ...state,
        beanState: action.state,
        statusText: action.statusText,
        source: action.source ?? state.source,
        session: action.session === undefined ? state.session : action.session,
        lastStatusTs: new Date().toISOString(),
        unavailable: false,
        preview: action.preview === undefined ? state.preview : action.preview,
      };
    case "setPaused":
      return {
        ...state,
        // Nothing reports while Bean is paused, so what she was showing would
        // otherwise stay on screen and come back, out of date, on resume.
        ...(action.paused === state.paused
          ? {}
          : {
              beanState: "idle" as const,
              heldEvent: null,
              preview: null,
              chats: [],
              unavailable: false,
              unavailableReason: null,
            }),
        paused: action.paused,
        preferences: { ...state.preferences, paused: action.paused },
        statusText: action.paused ? "Bean is paused" : "Observing Claude again",
      };
    case "setShowContent":
      return {
        ...state,
        preview: action.value ? state.preview : null,
        preferences: { ...state.preferences, showContent: action.value },
      };

    case "setUnavailable":
      if (!action.unavailable) {
        return {
          ...state,
          unavailable: false,
          unavailableReason: null,
          beanState: state.unavailable ? "idle" : state.beanState,
          statusText: state.unavailable
            ? "Waiting and watching"
            : state.statusText,
        };
      }
      return {
        ...state,
        unavailable: true,
        unavailableReason: action.reason ?? null,
        beanState: "sleepy",
        statusText: "Accessibility not available yet — waiting for permission",
      };
    case "setCurrentNote":
      return {
        ...state,
        preferences: { ...state.preferences, currentNote: action.value },
      };
    case "setManualMessage":
      return {
        ...state,
        preferences: { ...state.preferences, manualMessage: action.value },
      };
    case "setSound":
      return {
        ...state,
        preferences: {
          ...state.preferences,
          soundEnabled: action.soundEnabled,
        },
        muted: !action.soundEnabled,
      };
    case "setPhotoMode":
      return {
        ...state,
        preferences: { ...state.preferences, photoMode: action.photoMode },
        beanState: action.photoMode ? "message" : state.beanState,
      };
    case "setWelcomeShown":
      return {
        ...state,
        preferences: { ...state.preferences, welcomeShown: true },
      };
    case "loadPrefs": {
      const safe = sanitizePrefs(action.prefs, state.preferences);
      return {
        ...state,
        preferences: safe,
        muted: !safe.soundEnabled,
        paused: safe.paused,
        statusText: safe.paused ? "Bean is paused" : state.statusText,
      };
    }

    case "patchPrefs": {
      const allowed = Object.fromEntries(
        Object.entries(action.patch).filter(([key]) =>
          (SETTINGS_KEYS as readonly string[]).includes(key),
        ),
      );
      const safe = sanitizePrefs(
        { ...state.preferences, ...allowed },
        state.preferences,
      );
      const next = { ...state, preferences: safe, muted: !safe.soundEnabled };
      if (safe.paused !== state.paused)
        return reducer(next, { type: "setPaused", paused: safe.paused });
      return next;
    }

    case "resetSettings": {
      const reset = Object.fromEntries(
        SETTINGS_KEYS.map((key) => [key, defaultPrefs[key]]),
      ) as SettingsPatch;
      return reducer(state, { type: "patchPrefs", patch: reset });
    }

    case "releaseHeld":
      if (state.beanState !== "happy") return state;
      // With Claude Desktop closed nothing follows a finished Claude Code
      // turn, so the celebration has to end by itself.
      if (!state.heldEvent)
        return {
          ...state,
          beanState: "idle",
          statusText: "Waiting and watching",
          preview: null,
        };
      return nextStateFromEvent(
        state.heldEvent,
        { ...state, heldEvent: null },
        { afterCelebration: true },
      );

    case "resetForSession":
      return {
        ...state,
        beanState: "sleepy",
        source: "system",
        session: null,
        statusText: "No active session",
        preview: null,
        chats: [],
        unavailable: false,
        unavailableReason: null,
        lastStatusTs: null,
      };
    default:
      return state;
  }
}

export function sanitizePrefs(
  value: unknown,
  fallback: BeanPrefs = defaultPrefs,
): BeanPrefs {
  if (!value || typeof value !== "object" || Array.isArray(value))
    return { ...fallback };
  const input = value as Record<string, unknown>;
  const prefs = Object.fromEntries(
    Object.entries(fallback).map(([key, defaultValue]) => [
      key,
      (typeof input[key] === typeof defaultValue &&
        input[key] !== null &&
        Array.isArray(input[key]) === Array.isArray(defaultValue)) ||
      (key === "lastEventKey" &&
        (input[key] === null || typeof input[key] === "string"))
        ? input[key]
        : defaultValue,
    ]),
  ) as unknown as BeanPrefs;
  return {
    ...prefs,
    disabledActivities: prefs.disabledActivities.filter(
      (name): name is string => typeof name === "string",
    ),
    activityFrequency: oneOf(
      prefs.activityFrequency,
      ["calm", "normal", "lively"],
      fallback.activityFrequency,
    ),
    beanSize: oneOf(
      prefs.beanSize,
      ["small", "medium", "large"],
      fallback.beanSize,
    ),
    bubbleSize: oneOf(
      prefs.bubbleSize,
      ["small", "medium", "large"],
      fallback.bubbleSize,
    ),
    soundVolume: Number.isFinite(prefs.soundVolume)
      ? Math.min(100, Math.max(0, Math.round(prefs.soundVolume)))
      : fallback.soundVolume,
  };
}

function oneOf<T extends string>(value: string, options: T[], fallback: T): T {
  return (options as string[]).includes(value) ? (value as T) : fallback;
}

/** How long "Reply is ready!" stays up before quiet updates replace it. */
export const CELEBRATION_HOLD_MS = 6_000;

export function buildDedupKey(event: ClaudeEvent): string {
  return JSON.stringify([
    event.source,
    event.session,
    event.status,
    event.timestamp,
  ]);
}

export function connectionMessage(event: ClaudeEvent): string {
  switch (event.reason) {
    case "permission_denied":
      return "Allow Bean in System Settings → Privacy & Security → Accessibility.";
    case "claude_not_running":
      return "Open Claude Desktop. Bean will connect when its window is readable.";
    case "window_unavailable":
      return "Claude is running, but its window is unavailable. Open a Claude conversation.";
    case "interface_scanning":
      return "Claude’s interface is taking longer to read. Bean is retrying; bring the conversation window forward.";
    case "interface_unresponsive":
      return "Claude is not responding to Accessibility yet. Bean is retrying.";
    case "interface_unavailable":
      return "Open a conversation in Claude’s main window, then refresh Bean’s connection. If it still cannot read the interface, quit and reopen Claude.";
    default:
      return event.status === "unavailable"
        ? "Claude monitoring is unavailable."
        : "Claude Desktop is readable. Bean is listening.";
  }
}

export function nextStateFromEvent(
  event: ClaudeEvent,
  now: CompanionState,
  { afterCelebration = false }: { afterCelebration?: boolean } = {},
): CompanionState {
  const status = event.status;

  if (now.preferences.paused) {
    return now;
  }

  if (
    status === "completed" &&
    now.preferences.lastEventKey === buildDedupKey(event)
  )
    return now;
  if (
    now.lastStatusTs &&
    Date.parse(event.timestamp) < Date.parse(now.lastStatusTs)
  )
    return now;
  // Claude reports idle again within a second of finishing; let Bean finish
  // celebrating so the completion is actually noticeable. Work that another
  // session was already doing waits too; new work in the finished one does not.
  // The latest held update is kept and applied when the celebration ends, so
  // nothing that arrives meanwhile is lost.
  if (
    !afterCelebration &&
    now.beanState === "happy" &&
    (status === "idle" ||
      status === "reply" ||
      status === "message" ||
      (status === "working" &&
        (event.source !== now.source || event.session !== now.session))) &&
    Date.parse(event.timestamp) - Date.parse(now.preferences.lastCompletedAt) <
      CELEBRATION_HOLD_MS
  )
    return { ...now, heldEvent: event };
  const sameSession =
    now.session === event.session && now.source === event.source;
  const preview =
    now.preferences.showContent && event.source === "claude_code"
      ? event.preview === undefined
        ? sameSession
          ? now.preview
          : null
        : event.preview
      : null;
  now = {
    ...now,
    preview,
    unavailableReason: status === "unavailable" ? (event.reason ?? null) : null,
    heldEvent: null,
  };

  if (status === "unavailable") {
    return {
      ...now,
      unavailable: true,
      source: event.source,
      session: event.session,
      beanState: "sleepy",
      statusText: connectionMessage(event),
      preview: null,
      lastStatusTs: event.timestamp,
    };
  }

  if (status === "working" || status === "thinking") {
    return {
      ...now,
      unavailable: false,
      source: event.source,
      session: event.session,
      beanState: "thinking",
      statusText: `${event.source === "claude_code" ? "Claude Code" : event.source === "chat" ? "Chat" : "Cowork"} is running`,
      lastStatusTs: event.timestamp,
      preview,
    };
  }

  if (status === "reply") {
    return {
      ...now,
      unavailable: false,
      source: event.source,
      session: event.session,
      // Streaming a reply is still work in progress; Stop confirms completion.
      beanState: "thinking",
      statusText: "Claude is replying",
      lastStatusTs: event.timestamp,
      preview,
    };
  }
  if (status === "message") {
    return {
      ...now,
      unavailable: false,
      source: event.source,
      session: event.session,
      beanState: "message",
      statusText: "You are writing to Claude",
      lastStatusTs: event.timestamp,
    };
  }
  if (status === "completed") {
    const eventKey = buildDedupKey(event);
    return {
      ...now,
      unavailable: false,
      source: event.source,
      session: event.session,
      beanState: now.preferences.celebrateCompletions ? "happy" : "idle",
      preview,
      statusText: "Done — a completion heartbeat arrived",
      lastStatusTs: event.timestamp,
      preferences: {
        ...now.preferences,
        lastCompletedAt: event.timestamp,
        lastEventKey: eventKey,
      },
    };
  }

  if (status === "attention_needed") {
    return {
      ...now,
      unavailable: false,
      source: event.source,
      session: event.session,
      beanState: now.preferences.alertOnAttention ? "noticed" : "idle",
      statusText: "Needs attention",
      lastStatusTs: event.timestamp,
    };
  }

  if (status === "failed" || status === "stopped") {
    return {
      ...now,
      unavailable: false,
      source: event.source,
      session: event.session,
      beanState: "message",
      statusText: `Session ${status}`,
      lastStatusTs: event.timestamp,
    };
  }

  if (status === "idle") {
    return {
      ...now,
      unavailable: false,
      source: event.source,
      session: event.session,
      beanState: "idle",
      statusText: "Waiting and watching",
      lastStatusTs: event.timestamp,
    };
  }

  return {
    ...now,
    unavailable: false,
    source: event.source,
    session: event.session,
    beanState: "idle",
    statusText: "State updated",
    lastStatusTs: event.timestamp,
  };
}
