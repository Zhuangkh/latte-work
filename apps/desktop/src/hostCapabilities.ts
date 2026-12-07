import type { Response } from "./protocol";

const binaryBase64Support = new Map<string, boolean>();
const incrementalSyncSupport = new Map<string, boolean>();
const longPollSupport = new Map<string, boolean>();
const eventStreamSupport = new Map<string, boolean>();
const hostServerIds = new Map<string, string>();

export function recordHostHelloCapabilities(
  hostId: string,
  hello: Extract<Response, { kind: "hello" }>,
) {
  binaryBase64Support.set(hostId, hello.binary_base64 === true);
  incrementalSyncSupport.set(hostId, hello.incremental_sync === true);
  longPollSupport.set(hostId, hello.long_poll === true);
  eventStreamSupport.set(hostId, hello.event_stream === true);
  hostServerIds.set(hostId, hello.server_id);
}

export function clearHostCapabilities(hostId: string) {
  binaryBase64Support.delete(hostId);
  incrementalSyncSupport.delete(hostId);
  longPollSupport.delete(hostId);
  eventStreamSupport.delete(hostId);
  hostServerIds.delete(hostId);
}

export function supportsBinaryBase64(hostId: string): boolean {
  return binaryBase64Support.get(hostId) === true;
}

export function supportsIncrementalSync(hostId: string): boolean {
  return incrementalSyncSupport.get(hostId) === true;
}

export function supportsLongPoll(hostId: string): boolean {
  return longPollSupport.get(hostId) === true;
}

export function supportsEventStream(hostId: string): boolean {
  return eventStreamSupport.get(hostId) === true;
}

export function connectedServerId(hostId: string): string | undefined {
  return hostServerIds.get(hostId);
}
