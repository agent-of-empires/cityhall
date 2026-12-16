import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { Dashboard } from "../../lib/api";
import { SystemUsageWidget } from "./widgets";

const DATA: Dashboard = {
  sampled_at: "2026-01-01T00:00:00Z",
  stale: false,
  errors: [],
  system: {
    scope: "cityhall_container",
    cpu_percent: 0,
    cpu_count: 1,
    memory_used_bytes: 0,
    memory_total_bytes: 1,
    cgroup_memory: null,
    disk: null,
  },
  usage_supported: false,
  usage: [],
  workspaces: [],
  summary: {
    total_users: 0,
    running: 0,
    stopped: 0,
    not_created: 0,
    unknown: 0,
    provisioning: 0,
    usage_available: 0,
  },
  versions: [],
};

describe("SystemUsageWidget", () => {
  it("explains the host mount needed for disk metrics in Docker", () => {
    const markup = renderToStaticMarkup(<SystemUsageWidget data={DATA} />);

    expect(markup).toContain("SYSTEM_METRICS_DISK_PATH");
    expect(markup).toContain("mount the host path into the CityHall container");
    expect(markup).toContain("-v /var/lib/docker:/var/lib/docker:ro");
  });
});
