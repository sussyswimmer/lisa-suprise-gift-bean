// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import BeanCompanion from "./BeanCompanion";
import { spriteFramePosition } from "./BeanSprite";
import { BeanState, SpriteAsset } from "../types";

const run: SpriteAsset = {
  src: "/bean/sprites/run.png",
  frames: 8,
  fps: 12,
  facing: "right",
};

function companion(state: BeanState) {
  return (
    <BeanCompanion
      state={state}
      asset={state === "thinking" ? "/working.png" : "/idle.png"}
      restAsset="/idle.png"
      motions={{ run }}
      statusText="Waiting and watching"
      source="chat"
      session={null}
      preview={null}
      onDragStart={() => undefined}
    />
  );
}

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("Bean animations", () => {
  it("runs to the laptop when Claude starts working, then types", () => {
    const view = render(companion("idle"));
    view.rerender(companion("thinking"));
    const stage = view.container.querySelector(".bean-stage");
    expect(stage?.className).toContain("idle-activity-arrive");
    const sprite = view.container.querySelector<HTMLElement>(".is-sprite");
    expect(sprite?.style.backgroundImage).toContain("run.png");
    expect(view.container.querySelector(".faces-right")).toBeTruthy();

    act(() => vi.advanceTimersByTime(250));
    expect(Number(sprite?.dataset.frame)).toBeGreaterThan(0);

    act(() => vi.advanceTimersByTime(1_000));
    expect(stage?.className).toContain("idle-activity-breathe");
    expect(view.container.querySelector("img")?.getAttribute("src")).toBe(
      "/working.png",
    );
    expect(view.container.querySelector(".typing-pixels")).toBeTruthy();
  });

  it("plays one activity at a time and settles back to breathing", () => {
    vi.spyOn(Math, "random").mockReturnValue(0.45);
    const view = render(companion("idle"));
    const stage = () => view.container.querySelector(".bean-stage")!.className;
    act(() => vi.advanceTimersByTime(8_600));
    expect(stage()).not.toContain("idle-activity-breathe");
    act(() => vi.advanceTimersByTime(6_300));
    expect(stage()).toContain("idle-activity-breathe");
    vi.restoreAllMocks();
  });

  it("draws a scaled jump sheet larger, anchored at Bean's feet", () => {
    const view = render(
      <BeanCompanion
        state="happy"
        asset={{
          src: "/bean/sprites/happy.png",
          frames: 24,
          fps: 12,
          columns: 6,
          loop: false,
          scale: 1.5,
        }}
        statusText="Done"
        source="chat"
        session={null}
        preview={null}
        onDragStart={() => undefined}
      />,
    );
    const sprite = view.container.querySelector<HTMLElement>(".is-sprite")!;
    expect(sprite.style.width).toBe("192px");
    expect(sprite.style.bottom).toBe("0px");
    expect(sprite.style.left).toBe("calc(50% - 96px)");
    expect(view.container.querySelector(".bean-shell")?.className).toContain(
      "has-sprite",
    );
    act(() => vi.advanceTimersByTime(5_000));
    expect(sprite.dataset.frame).toBe("23");
  });

  it("ends an activity on time even while Claude flickers between states", () => {
    vi.spyOn(Math, "random").mockReturnValue(0.45);
    const view = render(companion("idle"));
    const stage = () => view.container.querySelector(".bean-stage")!.className;
    act(() => vi.advanceTimersByTime(8_600));
    expect(stage()).toContain("idle-activity-zoomies");
    view.rerender(companion("sleepy"));
    expect(stage()).toContain("idle-activity-breathe");
    for (let i = 0; i < 4; i++) {
      view.rerender(companion(i % 2 ? "sleepy" : "idle"));
      act(() => vi.advanceTimersByTime(1_000));
    }
    expect(stage()).toContain("idle-activity-breathe");
    vi.restoreAllMocks();
  });

  it("steps through horizontal and grid sprite sheets", () => {
    expect(spriteFramePosition(run, 0)).toEqual({
      backgroundSize: "800% 100%",
      backgroundPosition: "0% 0%",
    });
    expect(spriteFramePosition(run, 7).backgroundPosition).toBe("100% 0%");
    const grid = { ...run, frames: 6, columns: 3 };
    expect(spriteFramePosition(grid, 4)).toEqual({
      backgroundSize: "300% 200%",
      backgroundPosition: "50% 100%",
    });
    // 12 frames in a 4×4 grid: the empty last row still takes up space.
    const padded = { ...run, frames: 12, columns: 4, rows: 4 };
    expect(spriteFramePosition(padded, 11)).toEqual({
      backgroundSize: "400% 400%",
      backgroundPosition: "100% 66.66666666666666%",
    });
  });

  it("plays an activity's own sprite sheet instead of the CSS version", () => {
    // With peek off there are 7 choices; 0.2 picks the second, boba.
    vi.spyOn(Math, "random").mockReturnValue(0.2);
    const boba: SpriteAsset = {
      src: "/bean/sprites/boba.png",
      frames: 24,
      fps: 10,
    };
    const view = render(
      <BeanCompanion
        state="idle"
        asset="/idle.png"
        activities={{ boba }}
        disabledActivities={["peek"]}
        statusText="Waiting and watching"
        source="chat"
        session={null}
        preview={null}
        onDragStart={() => undefined}
      />,
    );
    act(() => vi.advanceTimersByTime(11_000));
    const stage = view.container.querySelector<HTMLElement>(".bean-stage")!;
    expect(stage.dataset.activity).toBe("boba");
    expect(stage.className).toContain("idle-activity-sheet");
    expect(
      view.container.querySelector<HTMLElement>(".is-sprite")?.style
        .backgroundImage,
    ).toContain("boba.png");
    expect(view.container.querySelector(".boba-cup")).toBeNull();
    vi.restoreAllMocks();
  });

  it("hides the speech bubble when Settings turns it off", () => {
    const view = render(
      <BeanCompanion
        state="idle"
        asset="/idle.png"
        showBubble={false}
        statusText="Waiting and watching"
        source="chat"
        session={null}
        preview={null}
        onDragStart={() => undefined}
      />,
    );
    expect(view.container.querySelector(".activity-bubble")).toBeNull();
  });
});

describe("chat bubbles", () => {
  const chat = (
    key: string,
    title: string | null,
    status: "working" | "failed" | "done" = "working",
  ) => ({
    key,
    source: "chat" as const,
    title,
    status,
    updatedAt: 0,
  });
  const withChats = (chats: ReturnType<typeof chat>[]) => (
    <BeanCompanion
      state="thinking"
      asset="/working.png"
      statusText="Chat is running"
      source="chat"
      session={null}
      preview={null}
      chats={chats}
      onDragStart={() => undefined}
    />
  );

  afterEach(cleanup);

  it("shows the chat's title above Bean", () => {
    const { container } = render(withChats([chat("a", "Trip ideas")]));
    expect(
      container.querySelector(".activity-bubble strong")?.textContent,
    ).toBe("Trip ideas");
    expect(container.textContent).toContain("Claude is working…");
  });

  it("says when the only session it follows failed", () => {
    const { container } = render(withChats([chat("a", "bean", "failed")]));
    expect(
      container.querySelector(".activity-bubble strong")?.textContent,
    ).toBe("bean");
    expect(container.textContent).toContain(
      "Session failed. Open Claude to continue.",
    );
  });

  it("marks a failed session next to a running one", () => {
    const { container } = render(
      withChats([chat("a", "bean", "failed"), chat("b", "Econ IA")]),
    );
    expect(container.querySelector(".chat-failed em")?.textContent).toBe(
      "failed",
    );
  });

  it("gives every running chat a line and summarises the rest", () => {
    const { container } = render(
      withChats([
        chat("a", "Trip ideas"),
        chat("b", "Tax questions"),
        chat("c", null, "done"),
        chat("d", "Recipes"),
      ]),
    );
    const rows = [...container.querySelectorAll(".chat-row strong")].map(
      (row) => row.textContent,
    );
    expect(rows).toEqual(["Trip ideas", "Tax questions"]);
    expect(container.textContent).toContain("+2 more");
  });
});
