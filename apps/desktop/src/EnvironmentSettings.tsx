import { useEffect, useRef, useState } from "react";
import {
  FolderOpen,
  Globe2,
  Monitor,
  Plus,
  RefreshCw,
  Trash2,
} from "lucide-react";
import { CopyButton } from "./MessageContent";
import {
  agentEnvironments,
  agentProviders,
  bindAgentProvider,
  chooseIdentityFile,
  connect,
  localHost,
  message,
  saveAgentEnvironment,
  type Host,
} from "./api";
import { formatEnvironment, parseEnvironment } from "./agentEnvironment";
import { isWindowsDesktop } from "./platform";
import { protocols } from "./ProviderSettings";
import type {
  AgentEnvironment,
  AgentInfo,
  Response,
  TimeoutProfile,
} from "./protocol";
import { SettingsPane } from "./SettingsPane";
import type { Workbench } from "./useWorkbench";
import {
  Badge,
  Button,
  Card,
  CardList,
  Disclosure,
  EmptyState,
  Field,
  IconButton,
  InputGroup,
  ItemRow,
  NoticeBanner,
  Select,
  TextArea,
  TextInput,
} from "./ui";

const setupCommands =
  'cargo build --release -p continue-server --locked\nmkdir -p "$HOME/.local/bin"\ninstall -m 755 target/release/latte-continue-server "$HOME/.local/bin/latte-continue-server"';

type Catalog = Extract<Response, { kind: "providers" }>;
type EnvironmentDraft = { text: string; saved: string };
type Auth = NonNullable<Host["auth"]>;

type SshDraft = {
  id: string;
  name: string;
  ssh: string;
  port: string;
  serverPath: string;
  platform: NonNullable<Host["platform"]>;
  auth: Auth;
  identityFile: string;
  password: string;
  timeoutProfile: TimeoutProfile;
  returnToEnvId: string | null;
};

function sshDraftFor(
  host?: Host,
  returnToEnvId: string | null = null,
): SshDraft {
  return {
    id: host?.id ?? crypto.randomUUID(),
    name: host?.name ?? "",
    ssh: host?.ssh ?? "",
    port: host?.port?.toString() ?? "",
    serverPath: host?.server_path ?? "",
    platform: host?.platform ?? "unix",
    auth: host?.auth ?? "none",
    identityFile: host?.identity_file ?? "",
    password: "",
    timeoutProfile: host?.timeout_profile ?? "standard",
    returnToEnvId,
  };
}

const timeoutProfileOptions: {
  value: TimeoutProfile;
  label: string;
  description: string;
}[] = [
  {
    value: "standard",
    label: "标准 (1×)",
    description: "本机或低延迟 SSD 环境：快速感知断连，重 I/O 默认 60s",
  },
  {
    value: "slow_disk",
    label: "慢盘 / Devbox (2×)",
    description: "远端大仓、网络盘或 FUSE 挂载：Git、快照与控制预算翻倍",
  },
  {
    value: "high_latency",
    label: "高延迟 / 跨区 (3×)",
    description: "跨区高 RTT 或重负载存储环境：提供最高安全余量",
  },
];

const authOptions: { value: Auth; label: string; description: string }[] = [
  {
    value: "none",
    label: "默认身份验证",
    description: "沿用系统 OpenSSH 配置或 SSH Agent",
  },
  {
    value: "identity_file",
    label: "身份文件",
    description: "指定本机 SSH 私钥文件路径",
  },
  {
    value: "password",
    label: "密码",
    description: "仅保存在本次运行内存中，不写入磁盘",
  },
];

function formatHostSummary(host: Host): string {
  if (!host.ssh) {
    return "本地内置环境 · 自动连接与平滑升级";
  }
  const authLabel =
    authOptions.find((option) => option.value === (host.auth ?? "none"))
      ?.label ?? "默认身份验证";
  const profileTag =
    host.timeout_profile && host.timeout_profile !== "standard"
      ? timeoutProfileOptions.find(
          (option) => option.value === host.timeout_profile,
        )?.label
      : null;
  return `${host.ssh}${host.port ? `:${host.port}` : ""} · ${authLabel}${
    profileTag ? ` · ${profileTag}` : ""
  }`;
}

export function EnvironmentSettings({
  state,
  active,
  onBusy,
  onClose,
  closeDisabled = false,
}: {
  state: Workbench;
  active: boolean;
  onBusy: (busy: boolean) => void;
  onClose?: () => void;
  closeDisabled?: boolean;
}) {
  const [selectedEnvId, setSelectedEnvId] = useState<string | null>(null);
  const [sshDraft, setSshDraft] = useState<SshDraft | null>(null);
  const [editingEnvAgentId, setEditingEnvAgentId] = useState<string | null>(
    null,
  );
  const [agents, setAgents] = useState<AgentInfo[]>([]);
  const [catalog, setCatalog] = useState<Catalog>();
  const [environments, setEnvironments] = useState<
    Record<string, AgentEnvironment>
  >({});
  const [draftsByHost, setDraftsByHost] = useState<
    Record<string, Record<string, EnvironmentDraft>>
  >({});
  const [loadingEnv, setLoadingEnv] = useState(false);
  const [savingSsh, setSavingSsh] = useState(false);
  const [savingAgentId, setSavingAgentId] = useState<string | null>(null);
  const [workingHost, setWorkingHost] = useState("");
  const [confirmRemoveId, setConfirmRemoveId] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [retry, setRetry] = useState(0);
  const [serverId, setServerId] = useState("");
  const [environmentSupported, setEnvironmentSupported] = useState(false);
  const generation = useRef(0);

  const busy = loadingEnv || savingSsh || !!savingAgentId || !!workingHost;
  const sshHosts = state.hosts.filter((h) => h.ssh);
  const allHosts = state.hosts.some((h) => h.id === "local")
    ? state.hosts
    : [localHost, ...state.hosts];

  const selectedHost = selectedEnvId
    ? allHosts.find((h) => h.id === selectedEnvId)
    : undefined;
  const windowsEnvironment =
    selectedHost?.platform === "windows" ||
    (selectedHost?.id === "local" && isWindowsDesktop());

  // When opened via "Add Remote" from ProjectDialog, jump straight to the Add SSH form.
  const openedFromProjectRef = useRef(false);
  useEffect(() => {
    if (!active) {
      openedFromProjectRef.current = false;
      setLoadingEnv(false);
      return;
    }
    if (state.settingsReturnToProject && !openedFromProjectRef.current) {
      openedFromProjectRef.current = true;
      setSelectedEnvId(null);
      setEditingEnvAgentId(null);
      setConfirmRemoveId(null);
      setError("");
      setNotice("");
      setSshDraft(sshDraftFor(undefined, null));
    }
  }, [active, state.settingsReturnToProject]);

  // Keep selectedEnvId valid if an SSH host is deleted externally.
  useEffect(() => {
    if (selectedEnvId && !allHosts.some((h) => h.id === selectedEnvId)) {
      setSelectedEnvId(null);
      setEditingEnvAgentId(null);
    }
  }, [selectedEnvId, allHosts]);

  // Load Code Agents, Default Providers, and custom ENV when inspecting an Environment.
  useEffect(() => {
    if (!active || !selectedHost || sshDraft) {
      setLoadingEnv(false);
      return;
    }
    setServerId("");
    setEnvironmentSupported(false);
    const current = ++generation.current;
    setLoadingEnv(true);
    setError("");
    setCatalog(undefined);
    setAgents([]);
    void (async () => {
      const [hello, target, savedEnvironments] = await Promise.all([
        connect(selectedHost),
        agentProviders(selectedHost.id),
        agentEnvironments(selectedHost.id),
      ]);
      if (hello.kind !== "hello") {
        throw new Error("无法读取 Code Agent，请检查环境连接和 Server 版本");
      }
      if (current !== generation.current) return;
      setServerId(hello.server_id);
      setEnvironmentSupported(hello.custom_agent_environment === true);
      if (target.kind !== "providers") {
        throw new Error("Provider 响应不匹配");
      }
      if (current !== generation.current) return;
      setAgents(hello.agents);
      setCatalog(target);
      setEnvironments(savedEnvironments);
      setDraftsByHost((values) => {
        const previous = values[selectedHost.id] ?? {};
        const nextDrafts = { ...previous };
        for (const agentId of new Set([
          ...hello.agents.map((entry) => entry.id),
          ...Object.keys(savedEnvironments),
          ...Object.keys(previous),
        ])) {
          const saved = formatEnvironment(savedEnvironments[agentId] ?? {});
          const prev = previous[agentId];
          nextDrafts[agentId] = {
            text: prev && prev.text !== prev.saved ? prev.text : saved,
            saved,
          };
        }
        return { ...values, [selectedHost.id]: nextDrafts };
      });
    })()
      .catch((cause) => {
        if (current === generation.current) setError(message(cause));
      })
      .finally(() => {
        if (current === generation.current) setLoadingEnv(false);
      });
    return () => {
      generation.current++;
    };
  }, [selectedHost, active, retry, sshDraft]);

  useEffect(() => {
    if (
      editingEnvAgentId &&
      catalog &&
      !agents.some((agent) => agent.id === editingEnvAgentId)
    ) {
      setEditingEnvAgentId(null);
    }
  }, [editingEnvAgentId, catalog, agents]);

  function updateSshDraft(patch: Partial<SshDraft>) {
    setSshDraft((prev) => prev && { ...prev, ...patch });
  }

  async function saveSsh(event: React.FormEvent) {
    event.preventDefault();
    if (!sshDraft || savingSsh) return;
    setError("");
    setNotice("");
    if (!sshDraft.name.trim() || !sshDraft.ssh.trim()) {
      setError("请填写显示名称和主机名");
      return;
    }
    const port = sshDraft.port.trim() ? Number(sshDraft.port.trim()) : null;
    if (
      port !== null &&
      (!Number.isInteger(port) || port < 1 || port > 65535)
    ) {
      setError("SSH 端口必须是 1–65535");
      return;
    }
    const existing = sshHosts.find((host) => host.id === sshDraft.id);
    if (
      sshDraft.auth === "password" &&
      !sshDraft.password &&
      (existing?.auth !== "password" ||
        existing.ssh !== sshDraft.ssh.trim() ||
        (existing.port ?? null) !== port)
    ) {
      setError("请输入本次连接使用的 SSH 密码");
      return;
    }
    const host: Host = {
      id: sshDraft.id,
      name: sshDraft.name.trim(),
      ssh: sshDraft.ssh.trim(),
      port,
      server_path: sshDraft.serverPath.trim(),
      platform: sshDraft.platform,
      auth: sshDraft.auth,
      identity_file:
        sshDraft.auth === "identity_file" ? sshDraft.identityFile.trim() : null,
      timeout_profile: sshDraft.timeoutProfile,
    };
    const returnTo = sshDraft.returnToEnvId;
    setSavingSsh(true);
    onBusy(true);
    try {
      await state.saveSshHost(
        host,
        sshDraft.auth === "password" ? sshDraft.password : undefined,
      );
      setSshDraft(null);
      if (returnTo) {
        setSelectedEnvId(returnTo);
        setRetry((v) => v + 1);
      }
    } catch (cause) {
      setError(message(cause));
    } finally {
      setSavingSsh(false);
      onBusy(false);
    }
  }

  async function removeSsh(host: Host) {
    setWorkingHost(host.id);
    onBusy(true);
    setError("");
    setNotice("");
    try {
      await state.removeSshHost(host.id);
      setConfirmRemoveId(null);
      if (selectedEnvId === host.id) {
        setSelectedEnvId(null);
        setEditingEnvAgentId(null);
      }
    } catch (cause) {
      setError(message(cause));
    } finally {
      setWorkingHost("");
      onBusy(false);
    }
  }

  async function pickIdentityFile() {
    try {
      const path = await chooseIdentityFile();
      if (path) updateSshDraft({ identityFile: path });
    } catch (cause) {
      setError(message(cause));
    }
  }

  function savedProviderIdFor(agentId: string): string {
    return (
      catalog?.bindings.find((b) => b.agent === agentId)?.provider_id || ""
    );
  }

  async function saveDefaultProvider(agent: AgentInfo, nextProviderId: string) {
    if (!selectedHost) return;
    const current = generation.current;
    const savedProvider = savedProviderIdFor(agent.id);
    if (nextProviderId === savedProvider) return;
    setSavingAgentId(agent.id);
    onBusy(true);
    setError("");
    setNotice("");
    try {
      const result = await bindAgentProvider(
        selectedHost.id,
        agent.id,
        nextProviderId || null,
      );
      if (result.kind !== "providers") {
        throw new Error("默认提供商保存响应不匹配");
      }
      if (current === generation.current) {
        setCatalog(result);
        setNotice(
          `已更新 ${agent.name} 的默认提供商；未覆盖偏好设置的项目新建对话时将默认采用该配置。`,
        );
      }
    } catch (cause) {
      if (current === generation.current) setError(message(cause));
    } finally {
      onBusy(false);
      setSavingAgentId(null);
    }
  }

  async function saveAgentEnv(agent: AgentInfo) {
    if (!selectedHost) return;
    const current = generation.current;
    const hostDrafts = draftsByHost[selectedHost.id] ?? {};
    const environmentText = hostDrafts[agent.id]?.text ?? "";
    const savedEnvText = formatEnvironment(environments[agent.id] || {});
    if (environmentText === savedEnvText) {
      setEditingEnvAgentId(null);
      return;
    }
    setSavingAgentId(agent.id);
    onBusy(true);
    setError("");
    setNotice("");
    try {
      const saved = await saveAgentEnvironment(
        selectedHost.id,
        agent.id,
        parseEnvironment(environmentText, windowsEnvironment),
        windowsEnvironment ? "windows" : selectedHost.platform,
      );
      if (current === generation.current) {
        const formatted = formatEnvironment(saved);
        setEnvironments((values) => ({ ...values, [agent.id]: saved }));
        setDraftsByHost((values) => ({
          ...values,
          [selectedHost.id]: {
            ...values[selectedHost.id],
            [agent.id]: { text: formatted, saved: formatted },
          },
        }));
        setNotice(
          "环境变量已保存；下次启动 Agent 实例时生效，正在执行的任务继续使用原配置。",
        );
        setEditingEnvAgentId(null);
      }
    } catch (cause) {
      if (current === generation.current) setError(message(cause));
    } finally {
      onBusy(false);
      setSavingAgentId(null);
    }
  }

  function cancelAgentEnv(agentId: string) {
    if (!selectedHost) return;
    const savedEnv = formatEnvironment(environments[agentId] ?? {});
    setDraftsByHost((values) => ({
      ...values,
      [selectedHost.id]: {
        ...values[selectedHost.id],
        [agentId]: { text: savedEnv, saved: savedEnv },
      },
    }));
    setError("");
    setEditingEnvAgentId(null);
  }

  // Subview A: Add or Edit SSH Environment connection form
  if (sshDraft) {
    const existingHost = sshHosts.find((host) => host.id === sshDraft.id);
    const editingExisting = !!existingHost;
    const parentLabel =
      sshDraft.returnToEnvId && existingHost ? existingHost.name : "环境";
    return (
      <SettingsPane
        title="环境"
        onClose={onClose}
        closeDisabled={closeDisabled || savingSsh}
        subview={{
          depth: sshDraft.returnToEnvId ? 2 : 1,
          parentTitle: parentLabel,
          title: editingExisting
            ? `编辑连接 · ${existingHost.name || "SSH 环境"}`
            : "添加 SSH 环境",
          backDisabled: savingSsh,
          onBack: () => {
            if (!document.querySelector(".ssh-password-modal")) {
              const backTarget = sshDraft.returnToEnvId;
              setSshDraft(null);
              setError("");
              if (backTarget) setSelectedEnvId(backTarget);
            }
          },
          status: savingSsh
            ? "正在连接并验证…"
            : "保存时自动检测远端 Server 连接",
          footer: (
            <>
              <Button
                variant="subtle"
                size="md"
                disabled={savingSsh}
                onClick={() => {
                  const backTarget = sshDraft.returnToEnvId;
                  setSshDraft(null);
                  setError("");
                  if (backTarget) setSelectedEnvId(backTarget);
                }}
              >
                取消
              </Button>
              <Button
                type="submit"
                form="ssh-host-form"
                variant="primary"
                size="md"
                busy={savingSsh}
              >
                {savingSsh ? "正在连接…" : "保存并连接"}
              </Button>
            </>
          ),
        }}
      >
        {error && <NoticeBanner tone="danger">{error}</NoticeBanner>}

        <Card>
          <form
            id="ssh-host-form"
            noValidate
            onSubmit={(event) => void saveSsh(event)}
          >
            <fieldset disabled={savingSsh} className="settings-subview-form">
              <div className="settings-form-grid">
                <Field label="显示名称" htmlFor="ssh-name">
                  <TextInput
                    id="ssh-name"
                    autoFocus
                    required
                    maxLength={100}
                    placeholder="例如：Devbox"
                    value={sshDraft.name}
                    onChange={(event) =>
                      updateSshDraft({ name: event.target.value })
                    }
                  />
                </Field>
                <Field label="主机名" htmlFor="ssh-host">
                  <TextInput
                    id="ssh-host"
                    required
                    monospace
                    placeholder="host.com 或 user@host.com"
                    value={sshDraft.ssh}
                    onChange={(event) =>
                      updateSshDraft({ ssh: event.target.value })
                    }
                  />
                </Field>
              </div>

              <div className="settings-form-grid">
                <Field label="SSH 端口（可选）" htmlFor="ssh-port">
                  <TextInput
                    id="ssh-port"
                    type="number"
                    min={1}
                    max={65535}
                    placeholder="默认 22"
                    value={sshDraft.port}
                    onChange={(event) =>
                      updateSshDraft({ port: event.target.value })
                    }
                  />
                </Field>

                <Field label="远程操作系统">
                  <Select
                    label="远程操作系统"
                    size="lg"
                    value={sshDraft.platform}
                    disabled={busy}
                    options={[
                      { value: "unix", label: "Linux / macOS" },
                      { value: "windows", label: "Windows" },
                    ]}
                    onChange={(value) =>
                      updateSshDraft({
                        platform: value as SshDraft["platform"],
                      })
                    }
                  />
                </Field>
                <Field label="身份验证方式">
                  <Select
                    label="身份验证方式"
                    size="lg"
                    value={sshDraft.auth}
                    options={authOptions}
                    disabled={savingSsh}
                    onChange={(auth) => updateSshDraft({ auth: auth as Auth })}
                  />
                </Field>
              </div>

              {sshDraft.auth === "identity_file" && (
                <Field label="身份文件" htmlFor="ssh-identity-file">
                  <InputGroup>
                    <TextInput
                      id="ssh-identity-file"
                      required
                      monospace
                      placeholder="/Users/name/.ssh/id_ed25519"
                      value={sshDraft.identityFile}
                      onChange={(event) =>
                        updateSshDraft({ identityFile: event.target.value })
                      }
                    />
                    <IconButton
                      label="选择身份文件"
                      variant="subtle"
                      size="lg"
                      disabled={savingSsh}
                      onClick={() => void pickIdentityFile()}
                    >
                      <FolderOpen size={16} />
                    </IconButton>
                  </InputGroup>
                </Field>
              )}

              {sshDraft.auth === "password" && (
                <Field
                  label="SSH 密码"
                  htmlFor="ssh-password"
                  hint="密码不会写入连接配置。应用重启后连接时会提示重新输入。"
                >
                  <TextInput
                    id="ssh-password"
                    type="password"
                    autoComplete="off"
                    placeholder={
                      sshHosts.some(
                        (host) =>
                          host.id === sshDraft.id && host.auth === "password",
                      )
                        ? "留空则使用本次运行已输入的密码"
                        : undefined
                    }
                    value={sshDraft.password}
                    onChange={(event) =>
                      updateSshDraft({ password: event.target.value })
                    }
                  />
                </Field>
              )}

              <Field
                label="远程 Server 路径（可选）"
                htmlFor="ssh-server-path"
                hint={
                  sshDraft.platform === "windows"
                    ? "留空自动查找已注册的 Server，或填写 Windows 绝对路径。"
                    : "留空时自动查找远端 ~/.local/bin/latte-continue-server 及 PATH。其他安装位置可填写绝对路径。"
                }
              >
                <TextInput
                  id="ssh-server-path"
                  monospace
                  placeholder={
                    sshDraft.platform === "windows"
                      ? "C:\\Tools\\latte-continue-server.exe"
                      : "自动查找远程 Server"
                  }
                  value={sshDraft.serverPath}
                  onChange={(event) =>
                    updateSshDraft({ serverPath: event.target.value })
                  }
                />
              </Field>

              <Field
                label="超时策略档位"
                hint="同时作用于客户端 RPC 与远端 Server 的 Git、快照和跨设备预算。"
              >
                <Select
                  label="超时策略档位"
                  size="lg"
                  value={sshDraft.timeoutProfile}
                  options={timeoutProfileOptions}
                  disabled={savingSsh}
                  onChange={(value) =>
                    updateSshDraft({ timeoutProfile: value as TimeoutProfile })
                  }
                />
              </Field>
            </fieldset>
          </form>
        </Card>
      </SettingsPane>
    );
  }

  // Subview B: Custom ENV editor for one Agent inside the selected Environment
  const editingEnvAgent =
    selectedHost && editingEnvAgentId && catalog
      ? agents.find((entry) => entry.id === editingEnvAgentId)
      : undefined;

  if (selectedHost && editingEnvAgent && catalog) {
    const hostDrafts = draftsByHost[selectedHost.id] ?? {};
    const environmentText = hostDrafts[editingEnvAgent.id]?.text ?? "";
    const savedEnvText = formatEnvironment(
      environments[editingEnvAgent.id] || {},
    );
    const environmentDirty = environmentText !== savedEnvText;
    let environmentError = "";
    try {
      parseEnvironment(environmentText, windowsEnvironment);
    } catch (cause) {
      environmentError = message(cause);
    }
    const savingThis = savingAgentId === editingEnvAgent.id;
    const canSave =
      !busy && environmentDirty && environmentSupported && !environmentError;

    return (
      <SettingsPane
        title="环境"
        onClose={onClose}
        closeDisabled={closeDisabled || busy}
        subview={{
          depth: 2,
          parentTitle: selectedHost.name,
          title: `${editingEnvAgent.name} 环境变量`,
          backDisabled: busy,
          onBack: () => {
            setError("");
            setEditingEnvAgentId(null);
          },
          status: savingThis
            ? "正在保存…"
            : environmentDirty
              ? "有未保存的修改"
              : "已保存",
          footer: (
            <>
              <Button
                variant="subtle"
                size="md"
                disabled={busy}
                onClick={() => cancelAgentEnv(editingEnvAgent.id)}
              >
                取消
              </Button>
              <Button
                variant="primary"
                size="md"
                busy={savingThis}
                disabled={!canSave}
                onClick={() => void saveAgentEnv(editingEnvAgent)}
              >
                {savingThis ? "正在保存…" : "保存"}
              </Button>
            </>
          ),
        }}
      >
        {error && <NoticeBanner tone="danger">{error}</NoticeBanner>}
        {notice && <NoticeBanner tone="success">{notice}</NoticeBanner>}

        <Card className="agent-card">
          <div className="settings-subview-form">
            <Field
              label="自定义环境变量（ENV）"
              htmlFor={`env-input-${editingEnvAgent.id}`}
              error={environmentError || undefined}
            >
              <TextArea
                id={`env-input-${editingEnvAgent.id}`}
                monospace
                invalid={!!environmentError}
                aria-label={`${editingEnvAgent.name} 环境变量`}
                aria-describedby={`environment-note-${editingEnvAgent.id}`}
                rows={6}
                spellCheck={false}
                autoCapitalize="off"
                autoCorrect="off"
                value={environmentText}
                disabled={busy || !environmentSupported}
                placeholder={
                  "HTTPS_PROXY=http://127.0.0.1:7890\nHTTP_PROXY=http://127.0.0.1:7890\nNO_PROXY=localhost,127.0.0.1"
                }
                onChange={(event) => {
                  const text = event.target.value;
                  setDraftsByHost((values) => ({
                    ...values,
                    [selectedHost.id]: {
                      ...values[selectedHost.id],
                      [editingEnvAgent.id]: {
                        text,
                        saved: formatEnvironment(
                          environments[editingEnvAgent.id] ?? {},
                        ),
                      },
                    },
                  }));
                }}
              />
              <p
                className="ui-field-hint"
                id={`environment-note-${editingEnvAgent.id}`}
                style={{ margin: "2px 0 0" }}
              >
                每行 NAME=value，值按原文传入，无需 export 或引号。仅作用于{" "}
                {selectedHost.name} 上的 {editingEnvAgent.name}
                ；留空可恢复继承环境。代理地址须能从该环境访问。
              </p>
              {!environmentSupported && (
                <p className="ui-field-hint" style={{ margin: "2px 0 0" }}>
                  此环境需要更新 Server 并重新连接，才能配置自定义环境变量。
                </p>
              )}
            </Field>
          </div>
        </Card>
      </SettingsPane>
    );
  }

  // Level 2: Selected Environment Detail (Connection Summary + Code Agents)
  if (selectedHost) {
    const isLocal = !selectedHost.ssh;
    const hostDrafts = draftsByHost[selectedHost.id] ?? {};
    return (
      <SettingsPane
        title="环境"
        onClose={onClose}
        closeDisabled={closeDisabled || busy}
        subview={{
          parentTitle: "环境",
          title: selectedHost.name,
          backDisabled: busy,
          onBack: () => {
            setError("");
            setNotice("");
            setEditingEnvAgentId(null);
            setSelectedEnvId(null);
          },
        }}
        actions={
          <>
            <Badge
              tone={
                loadingEnv && !serverId
                  ? "neutral"
                  : serverId
                    ? "success"
                    : "danger"
              }
            >
              {loadingEnv && !serverId
                ? "正在连接…"
                : serverId
                  ? "Server 已连接"
                  : "连接中断"}
            </Badge>
            {!isLocal && (
              <Button
                variant="subtle"
                size="sm"
                aria-label="编辑连接"
                disabled={busy}
                onClick={() => {
                  setError("");
                  setNotice("");
                  setSshDraft(sshDraftFor(selectedHost, selectedHost.id));
                }}
              >
                编辑连接
              </Button>
            )}
            <IconButton
              label="重新连接"
              variant="subtle"
              size="sm"
              disabled={busy}
              onClick={() => setRetry((v) => v + 1)}
            >
              <RefreshCw
                size={14}
                className={loadingEnv && !serverId ? "spin" : ""}
              />
            </IconButton>
          </>
        }
      >
        <p className="ui-field-hint" style={{ margin: 0 }}>
          {formatHostSummary(selectedHost)}
        </p>

        {error && <NoticeBanner tone="danger">{error}</NoticeBanner>}
        {notice && <NoticeBanner tone="success">{notice}</NoticeBanner>}
        {loadingEnv && !catalog && (
          <NoticeBanner tone="neutral">
            正在检测环境中的 Code Agent…
          </NoticeBanner>
        )}

        {catalog &&
          (agents.length > 0 ? (
            <CardList label="已安装的 Code Agent">
              {agents.map((agent) => {
                const savedProvider = savedProviderIdFor(agent.id);
                const defaultProvider = catalog.providers.find(
                  (p) => p.id === savedProvider,
                );
                const compatible = catalog.providers.filter((p) =>
                  agent.provider_protocols.includes(p.protocol),
                );
                const providerOptions = [
                  {
                    value: "",
                    label: "CLI 默认",
                    description: `新建对话默认沿用 ${selectedHost.name} 上的 Agent CLI 配置`,
                  },
                  ...compatible.map((p) => ({
                    value: p.id,
                    label: p.name,
                    description: `${protocols[p.protocol]} · ${p.model}`,
                  })),
                ];
                const savedEnv = environments[agent.id] ?? {};
                const savedEnvCount = Object.keys(savedEnv).length;
                const environmentText =
                  hostDrafts[agent.id]?.text ?? formatEnvironment(savedEnv);
                const envDirty =
                  environmentText !== formatEnvironment(savedEnv);

                return (
                  <ItemRow
                    key={agent.id}
                    data-agent-id={agent.id}
                    title={agent.name}
                    badge={
                      <>
                        {agent.available === false && (
                          <Badge tone="warning">未就绪</Badge>
                        )}
                        {defaultProvider ? (
                          <Badge tone="brand">{`默认 · ${defaultProvider.name}`}</Badge>
                        ) : (
                          <Badge>
                            {agent.provider_protocols.length
                              ? "CLI 默认"
                              : "仅 CLI"}
                          </Badge>
                        )}
                        {savedEnvCount > 0 && (
                          <Badge>{`ENV · ${savedEnvCount}`}</Badge>
                        )}
                        {envDirty && <Badge tone="warning">未保存修改</Badge>}
                      </>
                    }
                    subtitle={
                      agent.provider_protocols.length
                        ? agent.detail
                        : `${agent.detail} · 暂不支持 App Provider`
                    }
                    actions={
                      <>
                        {agent.provider_protocols.length > 0 && (
                          <Select
                            label={`${agent.name} 默认提供商`}
                            menuTitle="默认提供商"
                            variant="ghost"
                            size="sm"
                            align="end"
                            minMenuWidth={220}
                            value={savedProvider}
                            options={providerOptions}
                            disabled={busy || savingAgentId === agent.id}
                            onChange={(nextId) =>
                              void saveDefaultProvider(agent, nextId)
                            }
                          />
                        )}
                        <Button
                          variant="subtle"
                          size="sm"
                          aria-label={`配置 ${agent.name} 环境变量`}
                          disabled={busy}
                          onClick={() => {
                            setError("");
                            setNotice("");
                            setEditingEnvAgentId(agent.id);
                          }}
                        >
                          环境变量
                        </Button>
                      </>
                    }
                  />
                );
              })}
            </CardList>
          ) : (
            <EmptyState
              icon={<Monitor size={22} />}
              title="未检测到可用 Code Agent"
              description="请确认当前环境已安装 Code Agent CLI 并重新连接。"
            />
          ))}

        <p className="ui-field-hint" style={{ margin: 0 }}>
          默认提供商仅作为新建对话的初始配置；在发起第一轮对话前，可在输入框随时切换其他协议兼容的提供商。
        </p>

        {serverId && (
          <Disclosure title="连接详情">
            <div className="server-identity" style={{ margin: 0 }}>
              Server 实例<span>{serverId}</span>
            </div>
          </Disclosure>
        )}
      </SettingsPane>
    );
  }

  // Level 1: Unified Environments List (`本机` + SSH Environments)
  return (
    <SettingsPane
      title="环境"
      description="管理本机与远程 SSH 执行环境，配置各环境下的 Code Agent 默认提供商与环境变量。"
      className="ssh-settings environment-settings"
      onClose={onClose}
      closeDisabled={closeDisabled || busy}
      actions={
        <Button
          variant="elevated"
          size="sm"
          leading={<Plus size={14} />}
          disabled={busy}
          onClick={() => {
            setError("");
            setNotice("");
            setConfirmRemoveId(null);
            setSshDraft(sshDraftFor(undefined, null));
          }}
        >
          添加
        </Button>
      }
    >
      {error && <NoticeBanner tone="danger">{error}</NoticeBanner>}
      {notice && <NoticeBanner tone="success">{notice}</NoticeBanner>}

      <Disclosure title="准备远程环境" className="ssh-setup">
        <ol>
          <li>
            在终端运行 <code>ssh 你的主机</code>，核对并确认主机指纹。
          </li>
          <li>
            在远端安装并登录所需 Code Agent，用 <code>claude --version</code> 或{" "}
            <code>traex --version</code>、<code>codex --version</code>、
            <code>opencode --version</code> 检查。Server
            与桌面端应从同一版本源码构建。
          </li>
          <li>
            在远端源码目录执行（需要 Rust 1.97 和 C 编译器）：
            <pre>{setupCommands}</pre>
            <CopyButton text={setupCommands} label="复制安装命令" />
          </li>
          <li>
            运行 <code>~/.local/bin/latte-continue-server --help</code>{" "}
            检查可执行文件，然后点击右上角「添加」接入环境。无需手动常驻启动服务。
          </li>
        </ol>
        <p>
          Windows 远端需启用 OpenSSH 并安装同版本的 Server。以 SSH
          用户在远端运行 <code>latte-continue-server.exe daemon install</code>{" "}
          注册登录任务，然后选择 Windows，留空路径即可自动查找并启动 Server。
        </p>
        <p>
          连接失败时先检查 SSH 登录、主机指纹、Server 路径及版本；Code Agent
          不可用时检查远端 CLI 登录和非交互 Shell 的
          PATH。升级前先结束任务并关闭终端。
        </p>
      </Disclosure>

      <CardList label="环境列表">
        {allHosts.map((host) => {
          const isLocal = !host.ssh;
          const hostError = state.hostErrors[host.id];
          const checked = isLocal
            ? state.hostConnectionStatus?.("local") !== undefined
            : Object.hasOwn(state.hostErrors, host.id);
          const connStatus = state.hostConnectionStatus
            ? state.hostConnectionStatus(host.id)
            : hostError
              ? "failed"
              : checked
                ? "connected"
                : "connecting";
          const isWorking = workingHost === host.id;
          const confirmingRemove = !isLocal && confirmRemoveId === host.id;

          const badgeTone = isWorking
            ? "neutral"
            : hostError || connStatus === "failed"
              ? "danger"
              : connStatus === "connected" || checked
                ? "success"
                : "neutral";
          const badgeLabel = isWorking
            ? "正在处理…"
            : hostError || connStatus === "failed"
              ? "连接失败"
              : connStatus === "connected" || checked
                ? "已连接"
                : "等待连接";

          return (
            <ItemRow
              key={host.id}
              data-environment-id={host.id}
              icon={isLocal ? <Monitor size={16} /> : <Globe2 size={16} />}
              title={host.name || (isLocal ? "本机" : "SSH 环境")}
              badge={<Badge tone={badgeTone}>{badgeLabel}</Badge>}
              subtitle={
                confirmingRemove ? (
                  <span role="status" style={{ color: "var(--color-danger)" }}>
                    移除后此环境上的项目将从侧边栏隐藏。
                  </span>
                ) : hostError ? (
                  isLocal ? (
                    `本地内置环境 · ${hostError}`
                  ) : (
                    `${host.ssh}${host.port ? `:${host.port}` : ""} · ${hostError}`
                  )
                ) : (
                  formatHostSummary(host)
                )
              }
              actions={
                confirmingRemove ? (
                  <>
                    <Button
                      variant="subtle"
                      size="sm"
                      disabled={isWorking}
                      onClick={() => setConfirmRemoveId(null)}
                    >
                      取消
                    </Button>
                    <Button
                      variant="danger"
                      size="sm"
                      busy={isWorking}
                      onClick={() => void removeSsh(host)}
                    >
                      确认移除
                    </Button>
                  </>
                ) : (
                  <>
                    {!isLocal && (
                      <IconButton
                        label={`重新连接 ${host.name}`}
                        variant="ghost"
                        size="sm"
                        disabled={busy}
                        onClick={() => state.refreshHost(host)}
                      >
                        <RefreshCw
                          size={14}
                          className={isWorking ? "spin" : ""}
                        />
                      </IconButton>
                    )}
                    <Button
                      variant="subtle"
                      size="sm"
                      aria-label={`配置 ${host.name || (isLocal ? "本机" : "SSH 环境")}`}
                      disabled={busy}
                      onClick={() => {
                        setError("");
                        setNotice("");
                        setConfirmRemoveId(null);
                        setEditingEnvAgentId(null);
                        setSelectedEnvId(host.id);
                      }}
                    >
                      配置
                    </Button>
                    {!isLocal && (
                      <IconButton
                        label={`移除 ${host.name}`}
                        variant="ghost"
                        intent="danger"
                        size="sm"
                        disabled={busy}
                        onClick={() => setConfirmRemoveId(host.id)}
                      >
                        <Trash2 size={14} />
                      </IconButton>
                    )}
                  </>
                )
              }
            />
          );
        })}
      </CardList>
    </SettingsPane>
  );
}
