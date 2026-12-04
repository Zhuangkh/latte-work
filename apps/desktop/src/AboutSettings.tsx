import { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { BrandLogo } from "./BrandLogo";
import { CopyButton } from "./MessageContent";
import { SettingsPane } from "./SettingsPane";
import type { Workbench } from "./useWorkbench";
import {
  Badge,
  CardList,
  ItemRow,
  Section,
  SectionHeader,
  SettingRow,
} from "./ui";

const FALLBACK_VERSION = "0.1.0";
const APP_IDENTIFIER = "co.latte.continue";
const STATE_DIR = "~/.latte/continue";

export function AboutSettings({
  state,
  onClose,
  closeDisabled = false,
}: {
  state: Workbench;
  onClose?: () => void;
  closeDisabled?: boolean;
}) {
  const [version, setVersion] = useState(FALLBACK_VERSION);

  useEffect(() => {
    let active = true;
    void Promise.resolve()
      .then(() => getVersion())
      .then((resolved) => {
        if (active && typeof resolved === "string" && resolved.trim()) {
          setVersion(resolved.trim());
        }
      })
      .catch(() => {
        /* Web/test environments fall back to package version 0.1.0. */
      });
    return () => {
      active = false;
    };
  }, []);

  const hostName = state.host?.name || "本机";
  const hostAddress = state.host?.ssh || "local";
  const connectionState =
    state.hostConnectionStatus?.(state.host?.id ?? "local") ??
    (state.connected
      ? "connected"
      : state.connecting
        ? "connecting"
        : "disconnected");
  const connectionLabel =
    connectionState === "connected"
      ? "已连接"
      : connectionState === "connecting"
        ? "连接中"
        : "未连接";
  const connectionTone =
    connectionState === "connected"
      ? "success"
      : connectionState === "connecting"
        ? "warning"
        : "neutral";
  const sshHostCount = (state.hosts ?? []).filter((entry) => entry.ssh).length;
  const serverInstance = state.serverId?.trim() || "未连接";

  const diagnostics = [
    `Continue v${version} (${APP_IDENTIFIER})`,
    `Host: ${hostName} (${hostAddress}) [${connectionLabel}]`,
    `Server ID: ${serverInstance}`,
    `SSH Hosts: ${sshHostCount}`,
    `State Dir: ${STATE_DIR}`,
  ].join("\n");

  return (
    <SettingsPane
      title="关于"
      description="应用版本、当前主机状态与本地服务实例信息。"
      className="about-settings"
      onClose={onClose}
      closeDisabled={closeDisabled}
    >
      <CardList>
        <ItemRow
          icon={<BrandLogo size={22} />}
          title="Continue"
          badge={<Badge>v{version}</Badge>}
          subtitle="面向多智能体与远程开发主机的原生桌面工作台"
          actions={<CopyButton label="复制诊断信息" text={diagnostics} />}
        />
      </CardList>

      <Section>
        <SectionHeader title="运行环境" />
        <CardList>
          <SettingRow
            label="应用版本"
            description={`应用标识符：${APP_IDENTIFIER}`}
          >
            <code className="about-mono-value">v{version}</code>
          </SettingRow>
          <SettingRow
            label="当前工作主机"
            description={
              state.host?.ssh
                ? `SSH 目标：${state.host.ssh}`
                : "本机守护进程（latte-continue-server）"
            }
          >
            <span className="about-status-inline">
              <span>{hostName}</span>
              <Badge tone={connectionTone}>{connectionLabel}</Badge>
            </span>
          </SettingRow>
          <SettingRow
            label="服务实例标识"
            description={`本地状态目录：${STATE_DIR}`}
          >
            <code className="about-mono-value">{serverInstance}</code>
          </SettingRow>
          <SettingRow
            label="已配置 SSH 主机"
            description="沿用系统 OpenSSH 配置与主机密钥校验。"
          >
            <span className="about-tabular-value">{sshHostCount} 台</span>
          </SettingRow>
        </CardList>
      </Section>
    </SettingsPane>
  );
}
