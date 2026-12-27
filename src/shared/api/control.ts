import { invoke } from "./invoke";
import type { ControlCapabilities } from "./controlMode";

export * from "./controlMode";

export type BusRpcCallOptions = {
  profileId: string;
  method: string;
  params?: Record<string, unknown>;
  tabId?: string;
  timeoutMs?: number;
};

/** Queries the live control plane capabilities for a profile (`get_control_capabilities`). */
export const getControlCapabilities = (profileId: string) =>
  invoke<ControlCapabilities>("get_control_capabilities", { profileId });

/** Invokes a Control Bus v2 RPC method on a connected profile (`bus_rpc_call`). */
export const busRpcCall = <T = unknown>({
  profileId,
  method,
  params,
  tabId,
  timeoutMs,
}: BusRpcCallOptions) =>
  invoke<T>("bus_rpc_call", {
    profileId,
    method,
    ...(params !== undefined ? { params } : {}),
    ...(tabId !== undefined ? { tabId } : {}),
    ...(timeoutMs !== undefined ? { timeoutMs } : {}),
  });
