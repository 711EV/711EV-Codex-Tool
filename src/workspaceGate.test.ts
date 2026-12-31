// @vitest-environment jsdom
import { flushPromises, mount, type VueWrapper } from "@vue/test-utils";
import { createPinia } from "pinia";
import { nextTick } from "vue";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as tauri from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import App from "./App.vue";
import WorkspaceGate from "./components/WorkspaceGate.vue";
import { backend } from "./services/backend";
import { imageMcpService } from "./services/imageMcpService";
import { useWorkspaceStore } from "./stores/workspace";
import type { AppState, DiscoveryReport, Profile, SessionStats } from "./types";

vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
vi.mock("@tauri-apps/api/core", async (importOriginal) => ({
  ...await importOriginal<typeof import("@tauri-apps/api/core")>(),
  isTauri: vi.fn(() => false),
}));

let wrapper: VueWrapper | undefined;
let state: AppState;
let profiles: Profile[];

function report(items: Profile[] = profiles): DiscoveryReport {
  return { candidatesScanned: 2, discoveredCount: items.length, addedCount: items.length,
    refreshedCount: 0, removedCount: 0, unavailableCount: 0, issues: [], profiles: items };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

async function mountApp(selectedProfileId?: string) {
  const pinia = createPinia();
  const workspace = useWorkspaceStore(pinia);
  workspace.activeProfileId = selectedProfileId ?? null;
  wrapper = mount(App, { global: { plugins: [pinia] } });
  await flushPromises();
  return { wrapper, workspace };
}

beforeEach(async () => {
  vi.mocked(tauri.isTauri).mockReturnValue(false);
  state = structuredClone(await backend.getAppState());
  profiles = state.profiles;
  vi.spyOn(backend, "getAppState").mockResolvedValue(state);
  vi.spyOn(backend, "discoverProfiles").mockResolvedValue(report());
  vi.spyOn(backend, "providerConfigSave");
});

afterEach(() => {
  wrapper?.unmount();
  wrapper = undefined;
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

describe("workspace initialization gate", () => {
  it("scans on startup and enters a discovered directory even without a running client", async () => {
    vi.mocked(backend.getAppState).mockResolvedValue({ ...state, profiles: [] });
    const { wrapper, workspace } = await mountApp();
    expect(backend.discoverProfiles).toHaveBeenCalledTimes(1);
    expect(workspace.activeProfileId).toBe(profiles[0].id);
    expect(workspace.activeProfile?.appPath).toBeNull();
    expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(false);
    expect(wrapper.findAll(".provider-card").length).toBeGreaterThan(0);
    expect(wrapper.find('[data-testid="add-provider"]').exists()).toBe(true);
  });

  it("lets a pending profile apply a saved relay and opens the guide on the current card", async () => {
    const pending = { ...profiles[0], discoveryState: "pending" as const, codexHome: "D:/new/.codex" };
    vi.mocked(backend.discoverProfiles).mockResolvedValue(report([pending]));
    const getWorkspace = backend.providerWorkspace.bind(backend);
    let applied = false;
    vi.spyOn(backend, "providerWorkspace").mockImplementation(async (profileId) => {
      const snapshot = await getWorkspace(profileId);
      return { ...snapshot, providerBuckets: snapshot.providerBuckets.map((item) => ({
        ...item, isCurrent: applied && item.providerId === "custom",
      })) };
    });
    const apply = vi.spyOn(backend, "providerSwitch").mockImplementation(async (profileId, providerId) => {
      applied = true;
      return { profileId, providerId, configFile: "config.toml", authFile: "auth.json", restarted: false, warning: null };
    });
    const { wrapper, workspace } = await mountApp();
    expect(wrapper.text()).toContain("待创建");
    expect(wrapper.find('[data-testid="add-provider"]').exists()).toBe(true);
    expect(wrapper.text()).not.toContain("会话清理");
    expect(apply).not.toHaveBeenCalled();
    const relay = wrapper.findAll(".provider-card").find((card) => card.text().includes("custom"))!;
    await relay.get(".provider-use-button").trigger("click");
    await vi.waitFor(() => expect(workspace.activeProfile?.discoveryState).toBe("active"), { timeout: 3000 });
    expect(apply).toHaveBeenCalledWith(pending.id, "custom");
    expect(wrapper.text()).toContain("正在使用");
    expect(wrapper.text()).not.toContain("会话清理");
    expect(wrapper.text()).toContain("会话恢复");
  });

  it("makes an edited current provider directly applicable, then clears the pending state", async () => {
    const read = backend.providerConfigRead.bind(backend);
    let pending = false;
    vi.spyOn(backend, "providerConfigRead").mockImplementation(async (profileId, providerId) => ({
      ...await read(profileId, providerId),
      hasPendingChanges: pending && providerId === "custom",
    }));
    vi.mocked(backend.providerConfigSave).mockImplementation(async (input) => {
      pending = true;
      return backend.providerConfigRead(input.profileId, input.providerId);
    });
    const apply = vi.spyOn(backend, "providerSwitch").mockImplementation(async (profileId, providerId) => {
      pending = false;
      return { profileId, providerId, configFile: "config.toml", authFile: "auth.json", restarted: false, warning: null };
    });
    const { wrapper } = await mountApp();
    const relay = wrapper.findAll(".provider-card").find((card) => card.text().includes("custom"))!;
    const button = () => relay.get(".provider-use-button");
    expect(button().attributes("disabled")).toBeDefined();
    await relay.get('[aria-label="修改供应商配置"]').trigger("click");
    await flushPromises();
    await wrapper.findAll(".provider-config-modal input")[2].setValue("temporary-key");
    await wrapper.get(".provider-config-modal .primary-button").trigger("click");
    await flushPromises();
    expect(apply).not.toHaveBeenCalled();
    expect(button().text()).toBe("应用更改");
    await button().trigger("click");
    await vi.waitFor(() => expect(button().text()).toBe("正在使用"), { timeout: 3000 });
    expect(apply).toHaveBeenCalledTimes(1);
    expect(button().attributes("disabled")).toBeDefined();
  });

  it("uses the desktop opener for the guide and reports failure without changing the workspace", async () => {
    const apply = vi.spyOn(backend, "providerSwitch");
    const { wrapper } = await mountApp();
    vi.mocked(tauri.isTauri).mockReturnValue(true);
    vi.mocked(openUrl).mockRejectedValueOnce(new Error("无法启动浏览器"));
    await wrapper.get('[aria-label="会话恢复"]').trigger("click");
    await flushPromises();
    expect(openUrl).toHaveBeenCalledTimes(1);
    expect(openUrl).toHaveBeenCalledWith("https://docs.711ev.com/chatgpt-faq/faq/restore-chats.html");
    expect(wrapper.get(".app-message--danger").text()).toBe("恢复会话教程打开失败，请重试");
    expect(wrapper.find(".modal-dialog").exists()).toBe(false);
    expect(apply).not.toHaveBeenCalled();
  });

  it("moves the guide when a single card refresh detects a change of current provider", async () => {
    const snapshot = backend.providerWorkspace.bind(backend);
    const { wrapper } = await mountApp();
    expect(wrapper.get(".provider-card--current").text()).toContain("custom");
    vi.spyOn(backend, "providerWorkspace").mockImplementation(async (profileId) => {
      const data = await snapshot(profileId);
      return { ...data, providerBuckets: data.providerBuckets.map((item) => ({
        ...item, isCurrent: item.providerId === "openai",
      })) };
    });
    await wrapper.get('.provider-card [aria-label="刷新当前供应商信息"]').trigger("click");
    await flushPromises();
    expect(wrapper.findAll(".provider-card--current")).toHaveLength(1);
    expect(wrapper.findAll(".provider-card a")).toHaveLength(1);
    expect(wrapper.get(".provider-card--current").text()).toContain("官方账号");
    expect(wrapper.get(".provider-card--current a").text()).toBe("会话恢复");
  });

  it.each(["missing", "available"])("allows reapplying a signed-out official account (backup %s)", async (backup) => {
    const profile: Profile = backup === "missing"
      ? { ...profiles[0], discoveryState: "pending", providerId: "openai" }
      : { ...profiles[0], discoveryState: "active", providerId: "custom" };
    vi.mocked(backend.discoverProfiles).mockResolvedValue(report([profile]));
    const read = backend.providerConfigRead.bind(backend);
    const snapshot = backend.providerWorkspace.bind(backend);
    let applied = false;
    let loggedIn = false;
    let snapshotStatus = "missing";
    vi.spyOn(backend, "providerWorkspace").mockImplementation(async (profileId) => {
      const data = await snapshot(profileId);
      const providerBuckets = data.providerBuckets
        .filter((item) => item.providerId === "openai" || (backup === "available" && item.providerId === "custom"))
        .map((item) => ({ ...item, isCurrent: item.providerId === "openai" ? applied : !applied }));
      return { providerBuckets };
    });
    vi.spyOn(backend, "providerConfigRead").mockImplementation(async (profileId, providerId) => ({
      ...await read(profileId, providerId),
      authKind: loggedIn ? "oauth" : "missing",
      officialAuthSnapshotStatus: snapshotStatus,
    }));
    const apply = vi.spyOn(backend, "providerSwitch").mockImplementation(async (profileId, providerId) => {
      loggedIn = snapshotStatus === "available";
      applied = true;
      return { profileId, providerId, configFile: "config.toml", authFile: "auth.json", restarted: false, warning: null };
    });
    const { wrapper } = await mountApp();
    const card = wrapper.get(".provider-card");
    const button = card.get(".provider-use-button");
    expect(card.text()).toContain("未认证");
    expect(button.text()).toBe("立即使用");
    await button.trigger("click");
    await vi.waitFor(() => expect(wrapper.text()).toContain("是否重启 ChatGPT"), { timeout: 3000 });
    await wrapper.get(".modal-dialog .secondary-button").trigger("click");
    snapshotStatus = backup;
    await card.get('[aria-label="刷新当前供应商信息"]').trigger("click");
    await flushPromises();
    expect(card.text()).toContain("未认证");
    expect(button.text()).toBe("重新应用");
    expect(wrapper.findAll(".provider-card a")).toHaveLength(1);
    expect(card.get("a").text()).toBe("会话恢复");
    await button.trigger("click");
    await vi.waitFor(() => expect(wrapper.text()).toContain("是否重启 ChatGPT"), { timeout: 3000 });
    expect(apply).toHaveBeenCalledTimes(2);
    expect(apply).toHaveBeenLastCalledWith(profile.id, "openai");
    expect(button.text()).toBe(backup === "available" ? "正在使用" : "重新应用");
    await wrapper.get(".modal-dialog .secondary-button").trigger("click");
    loggedIn = true;
    await card.get('[aria-label="刷新当前供应商信息"]').trigger("click");
    await flushPromises();
    expect(card.text()).toContain("已认证");
    expect(button.text()).toBe("正在使用");
    expect(button.attributes("disabled")).toBeDefined();
    loggedIn = false;
    await wrapper.get('[data-testid="rediscover-providers"]').trigger("click");
    await flushPromises();
    expect(card.text()).toContain("未认证");
    expect(button.text()).toBe("重新应用");
  });

  it.each(["missing", "unavailable"])("blocks %s directories without exposing content controls", async (scenario) => {
    vi.mocked(backend.discoverProfiles).mockResolvedValue(report(scenario === "missing" ? [] :
      profiles.map((profile) => ({ ...profile, discoveryState: "unavailable" }))));
    const { wrapper, workspace } = await mountApp();
    expect(workspace.activeProfileId).toBeNull();
    expect(wrapper.get('[data-testid="workspace-gate"]').attributes("data-state")).toBe("missing");
    expect(wrapper.text()).toContain("未检测到 ChatGPT 客户端配置");
    expect(wrapper.text()).toContain("请先安装 ChatGPT 客户端，再点击「重新检测」。");
    expect(wrapper.find(".storage-bar").exists()).toBe(false);
    expect(wrapper.find(".provider-cards").exists()).toBe(false);
    expect(wrapper.find('[data-testid="add-provider"]').exists()).toBe(false);
    expect(wrapper.get(".app-content").findAll("button").map((button) => button.text()))
      .toEqual(["重新检测", "下载 ChatGPT"]);
    expect(wrapper.get(".desktop-titlebar").element.parentElement).toBe(wrapper.get(".app-frame").element);
    expect(wrapper.get(".app-footer").element.parentElement).toBe(wrapper.get(".app-frame").element);
    expect(wrapper.get('[data-testid="image-mcp"]').attributes("disabled")).toBeDefined();
    for (const key of ["Escape", "Tab", "Enter"]) {
      window.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
      await nextTick();
      expect(wrapper.find(".provider-config-modal").exists()).toBe(false);
      expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(true);
    }
    expect(backend.providerConfigSave).not.toHaveBeenCalled();
  });

  it("opens the list before all individual details finish loading", async () => {
    const detection = deferred<DiscoveryReport>();
    vi.mocked(backend.discoverProfiles).mockReturnValue(detection.promise);
    const { wrapper } = await mountApp();
    const gate = wrapper.getComponent(WorkspaceGate);
    expect(gate.attributes("data-state")).toBe("checking");
    expect(wrapper.get(".app-content").attributes("aria-busy")).toBe("true");
    expect(wrapper.find('[data-testid="add-provider"]').exists()).toBe(false);
    gate.vm.$emit("retry");
    gate.vm.$emit("retry");
    await flushPromises();
    expect(backend.discoverProfiles).toHaveBeenCalledTimes(1);

    const detail = deferred<Awaited<ReturnType<typeof backend.providerConfigRead>>>();
    const originalRead = backend.providerConfigRead.bind(backend);
    vi.spyOn(backend, "providerConfigRead").mockImplementation((profileId, providerId) =>
      providerId === "SHUAI-API" ? detail.promise : originalRead(profileId, providerId));
    detection.resolve(report());
    await flushPromises();
    expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(false);
    expect(wrapper.text()).toContain("SHUAI-API");
    expect(wrapper.text()).toContain("加载中");
    detail.resolve(await originalRead(profiles[0].id, "SHUAI-API"));
    await flushPromises();
    expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(false);
  });

  it("retries a real discovery, stays blocked when empty and enters after a directory appears", async () => {
    vi.mocked(backend.discoverProfiles).mockResolvedValue(report([]));
    const { wrapper, workspace } = await mountApp();
    await wrapper.get('[data-testid="retry-workspace"]').trigger("click");
    await flushPromises();
    expect(backend.discoverProfiles).toHaveBeenCalledTimes(2);
    expect(wrapper.get('[data-testid="workspace-gate"]').attributes("data-state")).toBe("missing");
    vi.mocked(backend.discoverProfiles).mockResolvedValue(report());
    await wrapper.get('[data-testid="retry-workspace"]').trigger("click");
    await flushPromises();
    expect(backend.discoverProfiles).toHaveBeenCalledTimes(3);
    expect(workspace.activeProfileId).toBe(profiles[0].id);
    expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(false);
  });

  it.each(["getAppState", "discoverProfiles", "providerWorkspace"] as const)(
    "holds failures from %s separately from ordinary errors and allows recovery", async (method) => {
      vi.mocked(backend.discoverProfiles).mockResolvedValue(report([profiles[0]]));
      vi.spyOn(backend, method).mockRejectedValueOnce(new Error("配置读取失败：测试权限错误"));
      const { wrapper, workspace } = await mountApp();
      expect(wrapper.get('[data-testid="workspace-gate"]').attributes("data-state")).toBe("failed");
      expect(wrapper.text()).toContain("配置检测失败");
      expect(wrapper.text()).toContain("配置读取失败：测试权限错误");
      expect(wrapper.text()).not.toContain("请先安装并启动");
      expect(wrapper.find('[data-testid="download-client"]').exists()).toBe(false);
      expect(wrapper.get('[data-testid="image-mcp"]').attributes("disabled")).toBeDefined();
      workspace.error = null;
      await nextTick();
      expect(wrapper.get('[data-testid="workspace-gate"]').attributes("data-state")).toBe("failed");
      expect(wrapper.text()).toContain("配置读取失败：测试权限错误");
      await wrapper.get('[data-testid="retry-workspace"]').trigger("click");
      await flushPromises();
      expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(false);
    },
  );

  it("isolates a provider detail failure and keeps the remaining cards usable", async () => {
    vi.spyOn(imageMcpService, "refreshIfInstalled").mockResolvedValue({
      path: "test/image-mcp.exe", platform: "windows", architecture: "amd64", installed: true,
      eligible: true, configRegistered: true, agentsConfigured: true,
    });
    const original = backend.providerConfigRead.bind(backend);
    vi.spyOn(backend, "providerConfigRead").mockImplementation((profileId, providerId) => {
      if (providerId === "SHUAI-API") return Promise.reject(new Error("供应商详情读取失败"));
      return original(profileId, providerId);
    });
    const { wrapper } = await mountApp();
    expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(false);
    const card = wrapper.findAll(".provider-card").find((entry) => entry.text().includes("SHUAI-API"))!;
    expect(card.text()).toContain("读取失败");
    expect(card.text()).not.toContain("未配置");
    expect(card.get(".provider-use-button").attributes("disabled")).toBeDefined();
    expect(wrapper.get('[data-testid="image-mcp"]').attributes("disabled")).toBeUndefined();
    expect(wrapper.text()).toContain("https://api.example.com/v1");
    vi.mocked(backend.providerConfigRead).mockImplementation(original);
    await card.get('[aria-label="刷新当前供应商信息"]').trigger("click");
    await flushPromises();
    expect(card.text()).not.toContain("读取失败");
  });

  it("deduplicates retry clicks until the pending discovery completes", async () => {
    vi.mocked(backend.discoverProfiles).mockResolvedValueOnce(report([]));
    const { wrapper } = await mountApp();
    const detection = deferred<DiscoveryReport>();
    vi.mocked(backend.discoverProfiles).mockReturnValueOnce(detection.promise);
    const gate = wrapper.getComponent(WorkspaceGate);
    await wrapper.get('[data-testid="retry-workspace"]').trigger("click");
    gate.vm.$emit("retry");
    gate.vm.$emit("retry");
    await flushPromises();
    expect(backend.discoverProfiles).toHaveBeenCalledTimes(2);
    expect(gate.attributes("data-state")).toBe("checking");
    expect(wrapper.find('[data-testid="retry-workspace"]').exists()).toBe(false);
    detection.resolve(report());
    await flushPromises();
    expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(false);
  });

  it.each([true, false])("retains a valid selection or replaces a stale one: %s", async (valid) => {
    const { workspace } = await mountApp(valid ? profiles[1].id : "removed-profile");
    expect(workspace.activeProfileId).toBe(valid ? profiles[1].id : profiles[0].id);
  });

  it("does not rediscover on focus or release a missing gate on external store changes", async () => {
    vi.mocked(backend.discoverProfiles).mockResolvedValue(report([]));
    const { wrapper, workspace } = await mountApp();
    workspace.appState = { ...state, profiles };
    workspace.activeProfileId = profiles[0].id;
    window.dispatchEvent(new Event("focus"));
    await flushPromises();
    expect(backend.discoverProfiles).toHaveBeenCalledTimes(1);
    expect(wrapper.get('[data-testid="workspace-gate"]').attributes("data-state")).toBe("missing");
  });

  it("opens the confirmed download URL without dismissing the gate and reports opener failures", async () => {
    vi.mocked(backend.discoverProfiles).mockResolvedValue(report([]));
    const { wrapper } = await mountApp();
    vi.mocked(tauri.isTauri).mockReturnValue(true);
    vi.mocked(openUrl).mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error("无法启动浏览器"));
    await wrapper.get('[data-testid="download-client"]').trigger("click");
    await flushPromises();
    expect(openUrl).toHaveBeenCalledWith("https://openai.com/zh-Hans-CN/codex/");
    expect(wrapper.get('[data-testid="workspace-gate"]').attributes("data-state")).toBe("missing");
    await wrapper.get('[data-testid="download-client"]').trigger("click");
    await flushPromises();
    expect(wrapper.text()).toContain("无法打开链接：无法启动浏览器");
    expect(wrapper.get('[data-testid="workspace-gate"]').attributes("data-state")).toBe("missing");
  });

  it("keeps normal refresh errors as inline errors after successful initialization", async () => {
    const { wrapper } = await mountApp();
    vi.spyOn(backend, "providerWorkspace").mockRejectedValue(new Error("普通刷新失败"));
    await wrapper.get('[data-testid="rediscover-providers"]').trigger("click");
    await flushPromises();
    expect(wrapper.get(".inline-error").text()).toContain("普通刷新失败");
    expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="add-provider"]').exists()).toBe(true);
  });

  it("discards initialization completion after unmount before loading provider details", async () => {
    const detection = deferred<DiscoveryReport>();
    vi.mocked(backend.discoverProfiles).mockReturnValue(detection.promise);
    const config = vi.spyOn(backend, "providerConfigRead");
    const { wrapper } = await mountApp();
    wrapper.unmount();
    detection.resolve(report());
    await flushPromises();
    expect(config).not.toHaveBeenCalled();
  });
});

describe("read-only session stats and feature isolation", () => {
  const zero = { activeRootThreadCount: 0, archivedThreadCount: 0, internalThreadCount: 0, totalBytes: 0 };

  it("renders usable cards before the scan, with one request per full refresh", async () => {
    const pending = deferred<SessionStats>();
    const scan = vi.spyOn(backend, "providerSessionStats").mockReturnValueOnce(pending.promise);
    const { wrapper, workspace } = await mountApp();
    expect(scan).toHaveBeenCalledTimes(1);
    const metrics = (index: number) => wrapper.findAll(".provider-card")[index]
      .findAll(".provider-card-stats strong").map((field) => field.text());
    expect(metrics(0)).toEqual(["—", "—", "—", "—"]);
    expect(wrapper.get(".provider-use-button").attributes("disabled")).toBeUndefined();
    expect(wrapper.get('[aria-label="修改供应商配置"]').attributes("disabled")).toBeUndefined();
    pending.resolve({ warning: "部分统计暂不可用", providers: {
      openai: zero, custom: { ...zero, activeRootThreadCount: 5, archivedThreadCount: null, totalBytes: null },
      history: { ...zero, activeRootThreadCount: 42 },
    } });
    await flushPromises();
    expect(metrics(0)).toEqual(["0", "0", "0", "0 B"]);
    expect(metrics(1)).toEqual(["5", "—", "0", "—"]);
    expect(workspace.counts.has("history")).toBe(false);
    expect(wrapper.text()).not.toContain("history");
    expect(wrapper.text()).toContain("部分统计暂不可用");
    await wrapper.get('[data-testid="rediscover-providers"]').trigger("click");
    await flushPromises();
    expect(scan).toHaveBeenCalledTimes(2);
    expect(metrics(1)).toEqual(["3", "0", "1", "666.4 KB"]);
    expect(wrapper.text()).not.toContain("部分统计暂不可用");
  });

  it("limits a card refresh to that provider and merges failures into a single message", async () => {
    const { wrapper, workspace } = await mountApp();
    const detail = vi.spyOn(backend, "providerConfigRead");
    const scan = vi.spyOn(backend, "providerSessionStats").mockRejectedValue(new Error("test"));
    const actions = wrapper.get(".provider-card--current");
    for (let i = 0; i < 2; i++) {
      await actions.get('[aria-label="刷新当前供应商信息"]').trigger("click");
      await flushPromises();
    }
    expect(wrapper.findAll(".app-message--warning")).toHaveLength(1);
    expect(actions.get(".provider-card-stats").text()).toContain("—");
    expect(actions.text()).toContain("修改配置");
    expect(workspace.counts.get("openai")).toEqual(zero);
    scan.mockResolvedValue({ warning: null, providers: {
      custom: zero, openai: { ...zero, totalBytes: 123 },
    } });
    await workspace.refreshProviders("custom");
    await flushPromises();
    expect(workspace.counts.get("custom")).toEqual(zero);
    expect(workspace.counts.get("openai")).toEqual(zero);
    expect(detail.mock.calls.map((args) => args[1])).toEqual(["custom", "custom", "custom"]);
    expect(wrapper.find(".app-message--warning").exists()).toBe(false);
  });

  it("discards old keys, counts and warnings after rapidly switching away and back", async () => {
    const oldStats = deferred<SessionStats>();
    const oldKey = deferred<string>();
    vi.spyOn(backend, "providerSessionStats").mockReturnValueOnce(oldStats.promise);
    vi.spyOn(backend, "providerConfigRevealKey").mockReturnValueOnce(oldKey.promise);
    const { workspace, wrapper } = await mountApp();
    for (const index of [1, 0]) {
      await wrapper.get('[data-testid="storage-location-switch"]').trigger("click");
      await wrapper.findAll(".storage-location-option")[index].trigger("click");
      await flushPromises();
      expect(workspace.activeProfileId).toBe(profiles[index].id);
      expect(workspace.currentProviderId).toBe(index ? "relay" : "custom");
      for (const detail of workspace.details.values()) expect(detail.config.profileId).toBe(profiles[index].id);
    }
    oldStats.resolve({ providers: { custom: { ...zero, totalBytes: 8888 } }, warning: "过期警告" });
    oldKey.resolve("stale-test-key");
    await flushPromises();
    expect(wrapper.text()).not.toContain("过期警告");
    expect(wrapper.text()).not.toContain("stale-test-key");
    expect(workspace.details.get("custom")?.apiKey).toBe("sk-demo-provider-key");
    expect(workspace.counts.get("custom")?.totalBytes).toBe(682424);
  });

  it("discards a visible draft when the selected directory changes", async () => {
    const { workspace, wrapper } = await mountApp();
    await wrapper.get('.provider-card--current [aria-label="修改供应商配置"]').trigger("click");
    expect(wrapper.find(".provider-config-modal").exists()).toBe(true);
    workspace.activeProfileId = profiles[1].id;
    await nextTick();
    expect(wrapper.find(".provider-config-modal").exists()).toBe(false);
    expect(workspace.details.size).toBe(0);
    expect(workspace.counts.size).toBe(0);
  });

  it("allows editing a restricted draft and keeps the reason on that card", async () => {
    const read = backend.providerConfigRead.bind(backend);
    vi.spyOn(backend, "providerConfigRead").mockImplementation(async (profileId, providerId) => ({
      ...await read(profileId, providerId),
      ...(providerId === "custom" && { canSwitch: false, switchBlockedReason: "auth.json 无法安全读取" }),
    }));
    const { wrapper } = await mountApp();
    const card = wrapper.get(".provider-card--current");
    expect(card.get(".provider-warning").text()).toContain("auth.json");
    expect(card.get(".provider-use-button").attributes("disabled")).toBeDefined();
    expect(wrapper.get(".provider-use-button").attributes("disabled")).toBeUndefined();
    await card.get('[aria-label="修改供应商配置"]').trigger("click");
    expect(wrapper.find(".provider-config-modal").exists()).toBe(true);
  });

  it("shows the rule warning alongside the successful switch restart prompt", async () => {
    const warning = "供应商已切换，部分生图规则未能清理";
    vi.spyOn(backend, "providerSwitch").mockResolvedValue({
      profileId: profiles[0].id, providerId: "openai", configFile: "config.toml", authFile: "auth.json",
      restarted: false, warning,
    });
    const { wrapper } = await mountApp();
    await wrapper.get(".provider-use-button").trigger("click");
    await vi.waitFor(() => expect(wrapper.text()).toContain("是否重启 ChatGPT"), { timeout: 3000 });
    expect(wrapper.get(".app-message--warning").text()).toContain(warning);
  });

  it("rediscovers a repaired home without losing the current selection or scanning twice", async () => {
    vi.mocked(backend.discoverProfiles).mockResolvedValueOnce({
      ...report([profiles[1]]), unavailableCount: 1, issues: [{ profileId: profiles[1].id, message: "备份暂不可用" }],
    });
    const scan = vi.spyOn(backend, "providerSessionStats");
    const { workspace, wrapper } = await mountApp();
    expect(workspace.activeProfileId).toBe(profiles[1].id);
    expect(wrapper.text()).toContain("备份暂不可用");
    expect(wrapper.get('[data-testid="storage-location-switch"]').attributes("disabled")).toBeDefined();
    await wrapper.get('[data-testid="rediscover-providers"]').trigger("click");
    await flushPromises();
    expect(wrapper.text()).not.toContain("备份暂不可用");
    expect(workspace.activeProfileId).toBe(profiles[1].id);
    expect(wrapper.get('[data-testid="storage-location-switch"]').attributes("disabled")).toBeUndefined();
    expect(scan.mock.calls).toEqual([[profiles[1].id], [profiles[1].id]]);
  });

  it("keeps the selector usable when the first home cannot open", async () => {
    vi.spyOn(backend, "providerWorkspace").mockRejectedValueOnce(new Error("目录不可访问"));
    const { workspace, wrapper } = await mountApp();
    expect(workspace.activeProfileId).toBe(profiles[1].id);
    expect(wrapper.find('[data-testid="workspace-gate"]').exists()).toBe(false);
    expect(wrapper.get('[data-testid="storage-location-switch"]').attributes("disabled")).toBeUndefined();
  });
});

describe("provider form guards", () => {
  it("reports an empty name only when a valid directory is selected", async () => {
    const { wrapper } = await mountApp();
    await wrapper.get('[data-testid="add-provider"]').trigger("click");
    await wrapper.get(".provider-config-modal .primary-button").trigger("click");
    expect(wrapper.text()).toContain("请填写供应商名称");
    expect(backend.providerConfigSave).not.toHaveBeenCalled();
  });

  it("saves the unedited 711EV preset with its captured directory", async () => {
    const { wrapper, workspace } = await mountApp();
    await wrapper.get('[data-testid="add-provider"]').trigger("click");
    await wrapper.get('.provider-config-modal [role="switch"]').trigger("click");
    await wrapper.get('.provider-config-modal input[type="password"]').setValue("sk-test-fake-key");
    await wrapper.get(".provider-config-modal .primary-button").trigger("click");
    await flushPromises();
    expect(backend.providerConfigSave).toHaveBeenCalledWith(expect.objectContaining({
      profileId: workspace.activeProfileId, providerId: "711EV", baseUrl: "https://ai-cn.711ev.com/v1", template: "711ev",
    }));
    expect(wrapper.text()).not.toContain("请填写供应商名称");
  });

  it("rejects stale open/save handlers after their directory disappears", async () => {
    const { wrapper, workspace } = await mountApp();
    const add = wrapper.get('[data-testid="add-provider"]');
    await add.trigger("click");
    await wrapper.get('.provider-config-modal [role="switch"]').trigger("click");
    const save = wrapper.get(".provider-config-modal .primary-button");
    workspace.appState = { ...state, profiles: [] };
    await save.trigger("click");
    await add.trigger("click");
    expect(wrapper.text()).toContain("未选择配置目录");
    expect(wrapper.text()).not.toContain("请填写供应商名称");
    expect(wrapper.find(".provider-config-modal").exists()).toBe(false);
    expect(backend.providerConfigSave).not.toHaveBeenCalled();
    expect(wrapper.get('[data-testid="workspace-gate"]').attributes("data-state")).toBe("missing");
  });
});
