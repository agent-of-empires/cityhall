import { useCallback, useEffect, useState } from "react";
import { Link } from "react-router-dom";
import { api, ApiError, can, type EnvironmentChoice, type ExposedEnvironment, type Me, type User } from "../lib/api";
import { PageBody, PageHeader, useReportCounts } from "./AppShell";
import {
  Banner,
  Button,
  ErrorText,
  Input,
  StatusText,
  Tag,
  rowActionClass,
  tableCardClass,
  tableClass,
  tableHeadClass,
  tdClass,
  thClass,
  trClass,
} from "./ui";
import { UserDialog } from "./UserDialog";

export function UsersPage({ me }: { me: Me }) {
  const canWrite = can(me, "users.write");
  const reportCounts = useReportCounts();
  const [users, setUsers] = useState<User[]>([]);
  const [roleNames, setRoleNames] = useState<Record<number, string>>({});
  const [error, setError] = useState<string | null>(null);
  const [dialog, setDialog] = useState<{ user: User | null } | null>(null);
  const [filter, setFilter] = useState("");
  const [environments, setEnvironments] = useState<EnvironmentChoice[]>([]);
  // Set after somebody left an environment whose shared access they could read.
  const [exposed, setExposed] = useState<{ person: string; environment: ExposedEnvironment } | null>(null);

  const load = useCallback(async () => {
    try {
      const loaded = await api.listUsers();
      setUsers(loaded);
      reportCounts({ users: loaded.length });
      setError(null);
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "could not load users");
    }
  }, [reportCounts]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!canWrite) return;
    api
      .listEnvironmentChoices()
      .then(setEnvironments)
      .catch(() => {});
  }, [canWrite]);

  useEffect(() => {
    if (!can(me, "roles.read")) return;
    api
      .listRoles()
      .then((rs) => setRoleNames(Object.fromEntries(rs.map((r) => [r.id, r.name]))))
      .catch(() => {});
  }, [me]);

  async function remove(user: User) {
    if (!confirm(`Delete user "${user.username}"?`)) return;
    try {
      const { change_shared_access: exposed } = await api.deleteUser(user.id);
      setExposed(exposed && { person: user.username, environment: exposed });
      await load();
    } catch (e) {
      setError(e instanceof ApiError ? e.message : "could not delete user");
    }
  }

  const q = filter.trim().toLowerCase();
  const filtered = q
    ? users.filter((u) => {
        const roleName = u.role_id !== null ? (roleNames[u.role_id] ?? "") : "";
        return (
          u.username.toLowerCase().includes(q) ||
          (u.email ?? "").toLowerCase().includes(q) ||
          roleName.toLowerCase().includes(q)
        );
      })
    : users;

  return (
    <>
      <PageHeader
        title="Users"
        meta={`${users.length} account${users.length === 1 ? "" : "s"}`}
        actions={
          canWrite && (
            <Button variant="primary" onClick={() => setDialog({ user: null })}>
              + New user
            </Button>
          )
        }
      />
      <PageBody className="space-y-3.5">
        {error && <ErrorText>{error}</ErrorText>}
        {exposed && (
          <Banner tone="warning">
            {exposed.person} could read the shared access of the environment "{exposed.environment.name}". Change it at
            the provider and the git host, then{" "}
            {can(me, "settings.write") ? (
              <Link to={`/environments/${exposed.environment.id}`} className="font-medium underline">
                enter the new one
              </Link>
            ) : (
              "have an admin enter the new one"
            )}
            .
          </Banner>
        )}

        <Input
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          placeholder="Filter by username, email or role"
          className="max-w-[320px]"
        />

        <div className={tableCardClass}>
          <table className={tableClass}>
            <thead>
              <tr className={tableHeadClass}>
                <th className={thClass}>Username</th>
                <th className={thClass}>Email</th>
                <th className={thClass}>Role</th>
                {canWrite && <th className={thClass}>Environment</th>}
                <th className={thClass}>Status</th>
                <th className={`${thClass} text-right`}>Actions</th>
              </tr>
            </thead>
            <tbody>
              {filtered.map((u) => {
                const roleName = u.role_id !== null ? (roleNames[u.role_id] ?? `#${u.role_id}`) : null;
                const environment = environments.find((e) =>
                  u.environment_id === null ? e.is_default : e.id === u.environment_id,
                );
                return (
                  <tr key={u.id} className={trClass}>
                    <td className={`${tdClass} text-text-bright`}>{u.username}</td>
                    <td className={`${tdClass} font-mono text-[12.5px] text-text-dim`}>{u.email ?? "-"}</td>
                    <td className={tdClass}>
                      {roleName ? <Tag>{roleName}</Tag> : <span className="text-text-dim">-</span>}
                    </td>
                    {canWrite && <td className={`${tdClass} text-text-dim`}>{environment?.name ?? "-"}</td>}
                    <td className={tdClass}>
                      {u.must_change_password ? (
                        <StatusText tone="waiting" glyph="◐">
                          must change password
                        </StatusText>
                      ) : (
                        <StatusText tone="idle" glyph="○">
                          active
                        </StatusText>
                      )}
                    </td>
                    <td className={tdClass}>
                      <div className="flex justify-end gap-3">
                        {canWrite && (
                          <button
                            type="button"
                            onClick={() => setDialog({ user: u })}
                            className={`${rowActionClass} font-mono text-xs text-text-faint hover:text-text`}
                          >
                            edit
                          </button>
                        )}
                        {canWrite && u.id !== me.id && (
                          <button
                            type="button"
                            onClick={() => remove(u)}
                            className={`${rowActionClass} font-mono text-xs text-error hover:text-error/80`}
                          >
                            del
                          </button>
                        )}
                      </div>
                    </td>
                  </tr>
                );
              })}
              {filtered.length === 0 && (
                <tr>
                  <td colSpan={canWrite ? 6 : 5} className={`${tdClass} py-8 text-center text-text-dim max-md:w-full`}>
                    {users.length === 0 ? "No users yet." : "No users match this filter."}
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </PageBody>

      {dialog && (
        <UserDialog
          me={me}
          user={dialog.user}
          environments={environments}
          onClose={() => setDialog(null)}
          onSaved={async (left) => {
            if (left && dialog.user) setExposed({ person: dialog.user.username, environment: left });
            await load();
          }}
        />
      )}
    </>
  );
}
