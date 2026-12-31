// @vitest-environment jsdom
import { flushPromises, mount, type VueWrapper } from "@vue/test-utils";
import { createPinia } from "pinia";
import { nextTick } from "vue";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { check, type DownloadEvent, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import App from "./App.vue";
import { appUpdater } from "./services/appUpdater";

vi.mock("@tauri-apps/plugin-updater", () => ({ check: vi.fn() }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn() }));

let app: VueWrapper;
let report: (event: DownloadEvent) => void;
let finish: () => void;
let fail: (error: unknown) => void;
const downloadAndInstall = vi.fn<Update["downloadAndInstall"]>();
const dialog = () => app.get(".application-update-modal");
const checkButton = () => app.get('[data-testid="check-application-update"]');
const start = (contentLength?: number) => report({ event: "Started", data: { contentLength } });
const chunk = (chunkLength: number) => report({ event: "Progress", data: { chunkLength } });

beforeEach(async () => {
  app = mount(App, { global: { plugins: [createPinia()] } });
  await flushPromises();
  vi.useFakeTimers({ toFake: ["performance", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] });
  // Keep workspace discovery in preview mode and exercise the real updater service.
  vi.stubGlobal("isTauri", true);
  downloadAndInstall.mockImplementation((onEvent) => new Promise<void>((resolve, reject) => {
    report = onEvent!;
    finish = resolve;
    fail = reject;
  }));
  vi.mocked(check).mockResolvedValue({
    version: "2.0.0", currentVersion: __APP_VERSION__, body: "更新说明",
    downloadAndInstall, close: vi.fn(),
  } as unknown as Update);
});

afterEach(async () => {
  app.unmount();
  await appUpdater.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

async function beginUpdate() {
  await checkButton().trigger("click");
  await flushPromises();
  expect(dialog().find('[role="progressbar"]').exists()).toBe(false);
  await dialog().get(".primary-button").trigger("click");
}

describe("application updates", () => {
  it("tracks cumulative bytes and a rolling three-second rate until verification and restart", async () => {
    await beginUpdate();
    expect(check).toHaveBeenCalledWith({ timeout: 15_000 });
    expect(downloadAndInstall).toHaveBeenCalledWith(expect.any(Function), { timeout: 120_000 });
    expect(dialog().text()).toContain("正在连接下载服务器…");
    for (const button of dialog().findAll("button")) expect(button.attributes("disabled")).toBeDefined();
    await dialog().get(".secondary-button").trigger("click");
    await dialog().get(".primary-button").trigger("click");
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await nextTick();
    expect(downloadAndInstall).toHaveBeenCalledTimes(1);
    expect(checkButton().attributes("disabled")).toBeDefined();

    const mb = 1024 * 1024;
    start(10 * mb);
    chunk(mb);
    await vi.advanceTimersByTimeAsync(1000);
    expect(dialog().text()).toContain("1.0 MB/s");
    chunk(2 * mb);
    await vi.advanceTimersByTimeAsync(1000);
    expect(dialog().text()).toContain("1.5 MB/s");
    chunk(2 * mb);
    await vi.advanceTimersByTimeAsync(1000);
    chunk(1.5 * mb);
    await vi.advanceTimersByTimeAsync(1000);
    expect(dialog().text()).toContain("6.5 MB / 10.0 MB");
    expect(dialog().text()).toContain("1.8 MB/s");
    expect(dialog().get('[role="progressbar"]').attributes("aria-valuenow")).toBe("65");
    expect(dialog().text()).toContain("65%");
    chunk(3.5 * mb - 1);
    await nextTick();
    expect(dialog().text()).not.toContain("100%");
    chunk(1);
    report({ event: "Finished" });
    await vi.advanceTimersByTimeAsync(12_000);
    expect(dialog().text()).toContain("下载完成，正在校验并安装…");
    expect(dialog().text()).not.toContain("等待网络");
    expect(dialog().text()).not.toContain("MB/s");
    expect(relaunch).not.toHaveBeenCalled();
    finish();
    await flushPromises();
    expect(relaunch).toHaveBeenCalledOnce();
    expect(dialog().text()).toContain("正在重启应用…");
  });

  it("handles an unknown total, slow traffic, stalls and recovery without a fake percentage", async () => {
    await beginUpdate();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(dialog().text()).toContain("正在等待网络响应");
    start();
    await vi.advanceTimersByTimeAsync(250);
    chunk(128);
    await vi.advanceTimersByTimeAsync(1000);
    expect(dialog().text()).toContain("正在下载更新包");
    expect(dialog().text()).toContain("128 B");
    expect(dialog().text()).toContain("43 B/s");
    expect(dialog().get('[role="progressbar"]').attributes("aria-valuenow")).toBeUndefined();
    expect(dialog().text()).not.toContain("%");
    await vi.advanceTimersByTimeAsync(8999);
    expect(dialog().text()).not.toContain("等待网络");
    chunk(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(dialog().text()).toContain("正在等待网络响应，请检查网络或系统代理…");
    expect(dialog().text()).toContain("0 B/s");
    chunk(3072);
    await vi.advanceTimersByTimeAsync(1000);
    expect(dialog().text()).toContain("1.0 KB/s");
    expect(dialog().text()).not.toContain("等待网络");
  });

  it("stops sampling if the dialog owner unmounts during a download", async () => {
    await beginUpdate();
    start(1024);
    chunk(64);
    app.unmount();
    expect(vi.getTimerCount()).toBe(0);
    report({ event: "Finished" });
    finish();
    await flushPromises();
    expect(relaunch).not.toHaveBeenCalled();
  });

  it("resets failed downloads and ignores late events from the previous attempt", async () => {
    await beginUpdate();
    start(100);
    chunk(55);
    const previous = report;
    await vi.advanceTimersByTimeAsync(1000);
    fail(new Error("timeout"));
    await flushPromises();
    expect(app.get(".app-message").text()).toBe("更新包下载失败，请检查网络后重试");
    expect(dialog().find(".application-update-progress").exists()).toBe(false);
    for (const button of dialog().findAll("button")) expect(button.attributes("disabled")).toBeUndefined();
    await dialog().get(".primary-button").trigger("click");
    previous({ event: "Finished" });
    start(0);
    chunk(3);
    await nextTick();
    expect(dialog().text()).toContain("3 B");
    expect(dialog().text()).not.toContain("55");
    expect(dialog().text()).not.toContain("%");
    expect(dialog().text()).not.toContain("B/s");
    expect(downloadAndInstall).toHaveBeenCalledTimes(2);
  });

  it.each([
    ["The signature verification failed", "更新包签名校验失败，请重新下载"],
    ["Failed to install package", "更新安装失败，请重试"],
  ])("localizes %s and allows dismissal after failure", async (error, message) => {
    await beginUpdate();
    report({ event: "Finished" });
    fail(error);
    await flushPromises();
    expect(app.get(".app-message").text()).toBe(message);
    expect(relaunch).not.toHaveBeenCalled();
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await nextTick();
    expect(app.find(".application-update-modal").exists()).toBe(false);
  });

  it("retries a failed restart without downloading or installing again", async () => {
    vi.mocked(relaunch).mockRejectedValueOnce("restart failed").mockResolvedValueOnce();
    await beginUpdate();
    report({ event: "Finished" });
    finish();
    await flushPromises();
    expect(dialog().get(".primary-button").text()).toBe("重启应用");
    await dialog().get(".primary-button").trigger("click");
    expect(relaunch).toHaveBeenCalledTimes(2);
    expect(downloadAndInstall).toHaveBeenCalledOnce();
  });

  it("reports connection errors without leaking the request URL", async () => {
    vi.mocked(check).mockRejectedValueOnce("error sending request for url (https://github.com/example)");
    await checkButton().trigger("click");
    await flushPromises();
    expect(app.get(".app-message").text()).toBe("无法连接 GitHub，请检查网络或系统代理后重试");
    expect(checkButton().attributes("disabled")).toBeUndefined();
    expect(app.find(".application-update-modal").exists()).toBe(false);
  });
});
