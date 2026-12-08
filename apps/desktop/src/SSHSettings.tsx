import { useState } from "react";
import { FolderOpen, Globe2, Plus, RefreshCw, Trash2 } from "lucide-react";
import { CopyButton } from "./MessageContent";
import { chooseIdentityFile, message, type Host } from "./api";
import type { TimeoutProfile } from "./protocol";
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
  TextInput,
} from "./ui";

const setupCommands =
  'cargo build --release -p continue-server --locked\nmkdir -p "$HOME/.local/bin"\ninstall -m 755 target/release/latte-continue-server "$HOME/.local/bin/latte-continue-server"';

type Auth = NonNullable<Host["auth"]>;
type Draft = {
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
};

function draftFor(host?: Host): Draft {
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
    description: "本机或低延迟 SSD 主机：快速感知断连，重 I/O 默认 60s",
  },
  {
    value: "slow_disk",
    label: "慢盘 / Devbox (2×)",
    description: "远端大仓、网络盘或 FUSE 挂载：Git、快照与控制预算翻倍",
  },
  {
    value: "high_latency",
    label: "高延迟 / 跨区 (3×)",
    description: "跨区高 RTT 或重负载存储主机：提供最高安全余量",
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

export function SSHSettings({
  state,
  onBusy,
  onClose,
  closeDisabled = false,
}: {
  state: Workbench;
  onBusy: (busy: boolean) => void;
  onClose?: () => void;
  closeDisabled?: boolean;
}) {
  const [draft, setDraft] = useState<Draft | null>(null);
  const [busy, setBusy] = useState(false);
  const [workingHost, setWorkingHost] = useState("");
  const [confirmRemoveId, setConfirmRemoveId] = useState<string | null>(null);
  const [error, setError] = useState("");
  const hosts = state.hosts.filter((host) => host.ssh);

  function update(patch: Partial<Draft>) {
    setDraft((value) => value && { ...value, ...patch });
  }

  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (!draft || busy) return;
    setError("");
    if (!draft.name.trim() || !draft.ssh.trim()) {
      setError("请填写显示名称和主机名");
      return;
    }
    const port = draft.port.trim() ? Number(draft.port.trim()) : null;
    if (
      port !== null &&
      (!Number.isInteger(port) || port < 1 || port > 65535)
    ) {
      setError("SSH 端口必须是 1–65535");
      return;
    }
    const existing = hosts.find((host) => host.id === draft.id);
    if (
      draft.auth === "password" &&
      !draft.password &&
      (existing?.auth !== "password" ||
        existing.ssh !== draft.ssh.trim() ||
        (existing.port ?? null) !== port)
    ) {
      setError("请输入本次连接使用的 SSH 密码");
      return;
    }
    const host: Host = {
      id: draft.id,
      name: draft.name.trim(),
      ssh: draft.ssh.trim(),
      port,
      server_path: draft.serverPath.trim(),
      platform: draft.platform,
      auth: draft.auth,
      identity_file:
        draft.auth === "identity_file" ? draft.identityFile.trim() : null,
      timeout_profile: draft.timeoutProfile,
    };
    setBusy(true);
    onBusy(true);
    try {
      await state.saveSshHost(
        host,
        draft.auth === "password" ? draft.password : undefined,
      );
      setDraft(null);
    } catch (cause) {
      setError(message(cause));
    } finally {
      setBusy(false);
      onBusy(false);
    }
  }

  async function remove(host: Host) {
    setWorkingHost(host.id);
    onBusy(true);
    setError("");
    try {
      await state.removeSshHost(host.id);
      setConfirmRemoveId(null);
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
      if (path) update({ identityFile: path });
    } catch (cause) {
      setError(message(cause));
    }
  }

  const existingHost = draft
    ? hosts.find((host) => host.id === draft.id)
    : undefined;
  const editingExisting = !!existingHost;

  if (draft) {
    return (
      <SettingsPane
        title="SSH 主机"
        onClose={onClose}
        closeDisabled={closeDisabled || busy}
        subview={{
          parentTitle: "SSH 主机",
          title: editingExisting
            ? `编辑 ${existingHost.name || "SSH 主机"}`
            : "添加 SSH 主机",
          backDisabled: busy,
          onBack: () => {
            if (!document.querySelector(".ssh-password-modal")) {
              setDraft(null);
              setError("");
            }
          },
          status: busy ? "正在连接并验证…" : "保存时自动检测远端 Server 连接",
          footer: (
            <>
              <Button
                variant="subtle"
                size="md"
                disabled={busy}
                onClick={() => {
                  setDraft(null);
                  setError("");
                }}
              >
                取消
              </Button>
              <Button
                type="submit"
                form="ssh-host-form"
                variant="primary"
                size="md"
                busy={busy}
              >
                {busy ? "正在连接…" : "保存并连接"}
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
            onSubmit={(event) => void save(event)}
          >
            <fieldset disabled={busy} className="settings-subview-form">
              <div className="settings-form-grid">
                <Field label="显示名称" htmlFor="ssh-name">
                  <TextInput
                    id="ssh-name"
                    autoFocus
                    required
                    maxLength={100}
                    placeholder="例如：Devbox"
                    value={draft.name}
                    onChange={(event) => update({ name: event.target.value })}
                  />
                </Field>
                <Field label="主机名" htmlFor="ssh-host">
                  <TextInput
                    id="ssh-host"
                    required
                    monospace
                    placeholder="host.com 或 user@host.com"
                    value={draft.ssh}
                    onChange={(event) => update({ ssh: event.target.value })}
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
                    value={draft.port}
                    onChange={(event) => update({ port: event.target.value })}
                  />
                </Field>

                <Field label="远程操作系统">
                  <Select
                    label="远程操作系统"
                    size="lg"
                    value={draft.platform}
                    disabled={busy}
                    options={[
                      { value: "unix", label: "Linux / macOS" },
                      { value: "windows", label: "Windows" },
                    ]}
                    onChange={(value) =>
                      update({ platform: value as Draft["platform"] })
                    }
                  />
                </Field>
                <Field label="身份验证方式">
                  <Select
                    label="身份验证方式"
                    size="lg"
                    value={draft.auth}
                    options={authOptions}
                    disabled={busy}
                    onChange={(auth) => update({ auth: auth as Auth })}
                  />
                </Field>
              </div>

              {draft.auth === "identity_file" && (
                <Field label="身份文件" htmlFor="ssh-identity-file">
                  <InputGroup>
                    <TextInput
                      id="ssh-identity-file"
                      required
                      monospace
                      placeholder="/Users/name/.ssh/id_ed25519"
                      value={draft.identityFile}
                      onChange={(event) =>
                        update({ identityFile: event.target.value })
                      }
                    />
                    <IconButton
                      label="选择身份文件"
                      variant="subtle"
                      size="lg"
                      disabled={busy}
                      onClick={() => void pickIdentityFile()}
                    >
                      <FolderOpen size={16} />
                    </IconButton>
                  </InputGroup>
                </Field>
              )}

              {draft.auth === "password" && (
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
                      hosts.some(
                        (host) =>
                          host.id === draft.id && host.auth === "password",
                      )
                        ? "留空则使用本次运行已输入的密码"
                        : undefined
                    }
                    value={draft.password}
                    onChange={(event) =>
                      update({ password: event.target.value })
                    }
                  />
                </Field>
              )}

              <Field
                label="远程 Server 路径（可选）"
                htmlFor="ssh-server-path"
                hint={
                  draft.platform === "windows"
                    ? "留空时自动查找用户安装目录及 PATH。远端可运行 latte-continue-server.exe daemon install 启用按需启动。"
                    : "留空时自动查找远端 ~/.local/bin/latte-continue-server 及 PATH。其他安装位置可填写绝对路径。"
                }
              >
                <TextInput
                  id="ssh-server-path"
                  monospace
                  placeholder={
                    draft.platform === "windows"
                      ? String.raw`C:\Tools\latte-continue-server.exe`
                      : "自动查找远程 Server"
                  }
                  value={draft.serverPath}
                  onChange={(event) =>
                    update({ serverPath: event.target.value })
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
                  value={draft.timeoutProfile}
                  options={timeoutProfileOptions}
                  disabled={busy}
                  onChange={(value) =>
                    update({ timeoutProfile: value as TimeoutProfile })
                  }
                />
              </Field>
            </fieldset>
          </form>
        </Card>
      </SettingsPane>
    );
  }

  return (
    <SettingsPane
      title="SSH 主机"
      description="管理远程项目使用的 SSH 主机。远程设备需先安装 Continue Server。"
      className="ssh-settings"
      onClose={onClose}
      closeDisabled={closeDisabled || busy || !!workingHost}
      actions={
        <Button
          variant="elevated"
          size="sm"
          leading={<Plus size={14} />}
          disabled={busy || !!workingHost}
          onClick={() => {
            setError("");
            setConfirmRemoveId(null);
            setDraft(draftFor());
          }}
        >
          添加
        </Button>
      }
    >
      {error && <NoticeBanner tone="danger">{error}</NoticeBanner>}

      <Disclosure title="准备远程设备" className="ssh-setup">
        <ol>
          <li>
            在终端运行 <code>ssh 你的主机</code>，核对并确认主机指纹。
          </li>
          <li>
            在远端安装并登录所需 Agent，用 <code>claude --version</code> 或{" "}
            <code>traex --version</code>、<code>codex --version</code>、
            <code>opencode --version</code> 检查。Server
            与桌面端应从同一版本源码构建。
          </li>
          <li>
            在 Unix 远端源码目录执行（需要 Rust 1.97 和 C 编译器）：
            <pre>{setupCommands}</pre>
            <CopyButton text={setupCommands} label="复制安装命令" />
          </li>
          <li>
            运行 <code>~/.local/bin/latte-continue-server --help</code>{" "}
            检查可执行文件，然后添加连接。无需手动常驻启动服务。
          </li>
        </ol>
        <p>
          Windows 远端需启用 OpenSSH，并安装同版本的 Server .exe。 在远端本机以
          SSH 用户运行 <code>latte-continue-server.exe daemon install</code>{" "}
          注册登录任务。选择 Windows
          后可留空路径，连接时会自动查找并启动已注册的 Server。
        </p>
        <p>
          连接失败时先检查 SSH 登录、主机指纹、Server 路径及版本；Agent
          不可用时检查远端 CLI 登录和非交互 Shell 的
          PATH。升级前先结束任务并关闭终端。
        </p>
      </Disclosure>

      {hosts.length ? (
        <CardList label="SSH 主机列表">
          {hosts.map((host) => {
            const status = state.hostErrors[host.id];
            const checked = Object.hasOwn(state.hostErrors, host.id);
            const authLabel = authOptions.find(
              (option) => option.value === (host.auth ?? "none"),
            )?.label;
            const profileTag =
              host.timeout_profile && host.timeout_profile !== "standard"
                ? timeoutProfileOptions.find(
                    (option) => option.value === host.timeout_profile,
                  )?.label
                : null;
            const confirmingRemove = confirmRemoveId === host.id;
            return (
              <ItemRow
                key={host.id}
                icon={<Globe2 size={16} />}
                title={host.name}
                badge={
                  <Badge
                    tone={
                      workingHost === host.id
                        ? "neutral"
                        : status
                          ? "danger"
                          : checked
                            ? "success"
                            : "neutral"
                    }
                  >
                    {workingHost === host.id
                      ? "正在处理…"
                      : status
                        ? "连接失败"
                        : checked
                          ? "已连接"
                          : "等待连接"}
                  </Badge>
                }
                subtitle={
                  confirmingRemove ? (
                    <span
                      role="status"
                      style={{ color: "var(--color-danger)" }}
                    >
                      移除后此设备上的项目将从侧边栏隐藏。
                    </span>
                  ) : status ? (
                    `${host.ssh}${host.port ? `:${host.port}` : ""} · ${status}`
                  ) : (
                    `${host.ssh}${host.port ? `:${host.port}` : ""} · ${authLabel}${profileTag ? ` · ${profileTag}` : ""}`
                  )
                }
                actions={
                  confirmingRemove ? (
                    <>
                      <Button
                        variant="subtle"
                        size="sm"
                        disabled={!!workingHost || busy}
                        onClick={() => setConfirmRemoveId(null)}
                      >
                        取消
                      </Button>
                      <Button
                        variant="danger"
                        size="sm"
                        disabled={!!workingHost || busy}
                        onClick={() => void remove(host)}
                      >
                        确认移除
                      </Button>
                    </>
                  ) : (
                    <>
                      <IconButton
                        label="重新连接"
                        variant="ghost"
                        size="sm"
                        disabled={!!workingHost || busy}
                        onClick={() => void state.refreshHost(host)}
                      >
                        <RefreshCw size={14} />
                      </IconButton>
                      <Button
                        variant="ghost"
                        size="sm"
                        disabled={!!workingHost || busy}
                        onClick={() => {
                          setError("");
                          setConfirmRemoveId(null);
                          setDraft(draftFor(host));
                        }}
                      >
                        编辑
                      </Button>
                      <IconButton
                        label={`移除 ${host.name}`}
                        variant="ghost"
                        intent="danger"
                        size="sm"
                        disabled={!!workingHost || busy}
                        onClick={() => {
                          setError("");
                          setConfirmRemoveId(host.id);
                        }}
                      >
                        <Trash2 size={14} />
                      </IconButton>
                    </>
                  )
                }
              />
            );
          })}
        </CardList>
      ) : (
        <EmptyState
          icon={<Globe2 size={22} />}
          title="尚未添加 SSH 连接"
          description="添加远程开发机后，即可与本机项目共享一致的会话、文件与终端体验。"
        />
      )}

      <p className="ui-field-hint" style={{ margin: 0 }}>
        默认身份验证使用现有 OpenSSH 配置或 SSH
        Agent。首次连接请先在终端确认主机指纹。密码仅在本次应用运行期间保留；重启后连接时会提示重新输入。
      </p>
    </SettingsPane>
  );
}
