import type { Page } from "@playwright/test";
import type { Request, Response } from "../src/protocol";

export declare class RealServerBridge {
  readonly stateDir: string;
  readonly homeDir: string;
  readonly projectDir: string;

  static start(): Promise<RealServerBridge>;
  request(payload: Request): Promise<Response>;
  install(page: Page): Promise<void>;
  readProjectFile(relativePath: string): string | null;
  writeProjectFile(relativePath: string, content: string): void;
  readStateFile(relativePath: string): string | null;
  close(): Promise<void>;
}

export declare function verifyGitEnvIsolation(): Promise<{
  callerHeadUnchanged: boolean;
  callerCommitCount: number;
  callerUserName: string;
  callerStatus: string;
  fixtureHasDistinctHead: boolean;
}>;
