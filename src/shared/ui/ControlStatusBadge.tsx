import { useEffect, useState } from "react";
import { Badge, Tooltip, cn, type BadgeColor } from "@proxyshard/shardx-ui-kit";
import {
  controlStatusKind,
  getControlCapabilities,
  type ControlCapabilities,
  type ControlStatusKind,
} from "../api/control";
import { useT } from "../i18n";
import { StatusDot, type StatusDotTone } from "./StatusDot";

/** Loads a running profile's live control capabilities, returning null when stopped or unavailable. */
export function useControlCapabilities(profileId: string | null, active: boolean): ControlCapabilities | null {
  const [caps, setCaps] = useState<ControlCapabilities | null>(null);
  useEffect(() => {
    if (!active || !profileId) {
      setCaps(null);
      return;
    }
    let alive = true;
    setCaps(null);
    getControlCapabilities(profileId)
      .then((next) => { if (alive) setCaps(next); })
      .catch(() => { if (alive) setCaps(null); });
    return () => { alive = false; };
  }, [profileId, active]);
  return caps && caps.profile_id === profileId ? caps : null;
}

const VISUAL: Record<Exclude<ControlStatusKind, "offline">, { color: BadgeColor; dot: StatusDotTone }> = {
  zero_cdp: { color: "success", dot: "success" },
  os_input: { color: "information", dot: "info" },
  motion_cdp: { color: "gray", dot: "neutral" },
};

/** Compact pill showing whether a live session uses Zero-CDP, OS input, or Motion CDP. */
export function ControlStatusBadge({ caps, className }: { caps: ControlCapabilities | null; className?: string }) {
  const t = useT();
  const kind = controlStatusKind(caps);
  if (kind === "offline" || !caps) return null;
  const backend = caps.os_input_backend;
  const label =
    kind === "zero_cdp" ? t("controlStatus.zeroCdp")
    : kind === "os_input" ? t("controlStatus.osInput")
    : t("controlStatus.motionCdp");
  const tip =
    kind === "zero_cdp" ? t("controlStatus.zeroCdpTip", { backend })
    : kind === "os_input" ? t("controlStatus.osInputTip", { backend })
    : t("controlStatus.motionCdpTip");
  const { color, dot } = VISUAL[kind];
  return (
    <Tooltip content={tip}>
      <Badge
        shape="pill"
        color={color}
        data-control-status={kind}
        className={cn("max-w-full", className)}
        lead={<StatusDot tone={dot} />}
      >
        <span className="min-w-0 truncate">{label}</span>
        <span className="sr-only">{tip}</span>
      </Badge>
    </Tooltip>
  );
}
