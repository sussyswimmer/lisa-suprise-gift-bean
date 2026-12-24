import { expect, it, vi } from "vitest";
import { installClaudeCodeHooks } from "./platform";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

it("installs hooks one at a time, so the newest preview choice wins", async () => {
  const finish: { resolve: () => void; reject: (error: Error) => void }[] = [];
  invoke.mockImplementation(
    () =>
      new Promise<void>((resolve, reject) => finish.push({ resolve, reject })),
  );
  const on = installClaudeCodeHooks(true);
  const off = installClaudeCodeHooks(false);
  await vi.waitFor(() => expect(finish).toHaveLength(1));
  expect(invoke).toHaveBeenLastCalledWith("install_claude_code_hooks", {
    includeContent: true,
  });

  // A failed install is reported to its caller and does not block the next.
  finish[0].reject(new Error("disk full"));
  await expect(on).rejects.toThrow("disk full");
  await vi.waitFor(() => expect(finish).toHaveLength(2));
  expect(invoke).toHaveBeenLastCalledWith("install_claude_code_hooks", {
    includeContent: false,
  });
  finish[1].resolve();
  await off;
});
