import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

interface ActiveDownloadInfo {
  item_key: string;
  title: string;
  downloaded_bytes: number;
  total_bytes: number;
}

type Status = {
  state: string;
  total_items: number;
  downloaded_count: number;
  pending_count: number;
  deleted_locally_count: number;
  error_count: number;
  active_downloads: number;
  active_downloads_list?: ActiveDownloadInfo[];
  last_sync_at: number;
  last_error: string | null;
};

type RecentItem = {
  item_key: string;
  title: string;
  size: number;
  ext: string;
  date: number;
  sync_status: string;
  error_message: string;
  local_path: string;
};

export default function StatusTab() {
  const [status, setStatus] = useState<Status | null>(null);
  const [recent, setRecent] = useState<RecentItem[]>([]);
  const [errorItems, setErrorItems] = useState<RecentItem[]>([]);
  const [activeListTab, setActiveListTab] = useState<"recent" | "errors">("recent");

  const fmtSize = (bytes: number) => {
    if (bytes < 1024) return bytes + " Б";
    if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(1) + " КБ";
    return (bytes / (1024 * 1024)).toFixed(1) + " МБ";
  };

  const fmtDate = (ts: number) => {
    return new Date(ts * 1000).toLocaleString("ru-RU");
  };

  const [loading, setLoading] = useState<boolean>(false);

  const refreshData = async () => {
    try {
      const [s, recentItems, errs] = await Promise.all([
        invoke("get_status") as Promise<Status>,
        invoke("get_recent_items", { limit: 50 }) as Promise<RecentItem[]>,
        invoke("get_error_items", { limit: 200 }) as Promise<RecentItem[]>,
      ]);
      setStatus(s);
      setRecent(recentItems);
      setErrorItems(errs);
    } catch (e) {
      console.error(e);
    }
  };

  const handleSyncNow = async () => {
    try {
      setLoading(true);
      await invoke("sync_now");
      // Сразу принудительно перечитать статус и последние файлы
      await refreshData();
    } catch (err: any) {
      console.warn("Синхронизация завершилась с ошибкой:", err);
      // Обновляем данные, чтобы красная плашка со статусом показала причину
      await refreshData();
    } finally {
      setLoading(false);
    }
  };

  const handleTogglePause = async () => {
    if (!status) return;
    try {
      if (status.state === "paused") {
        await invoke("resume_sync");
      } else {
        await invoke("pause_sync");
      }
      await refreshData();
    } catch (e) {
      console.warn("Toggle pause error:", e);
    }
  };

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;

    refreshData();
    listen<Status>("sync:status", (event) => {
      if (!active) return;
      setStatus(event.payload);
    }).then((un) => {
      if (active) {
        unlisten = un;
      } else {
        un();
      }
    });

    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  const stateLabel = (s: string) => {
    switch (s) {
      case "idle": return "Спящий режим";
      case "syncing": return "Синхронизация истории ВК…";
      case "downloading": return "Скачивание файлов…";
      case "paused": return "На паузе";
      case "error": return "Ошибка";
      default: return s;
    }
  };

  if (!status) return <div className="tab-pane">Загрузка…</div>;

  return (
    <div className="tab-pane">
      <div className="status-card">
        <h2>Статус синхронизации</h2>
        <div className="state-row">
          <span className={`badge ${status.state}`}>{stateLabel(status.state)}</span>
          {status.last_error && (
            <span className="badge error">Ошибка: {status.last_error}</span>
          )}
        </div>
        <div className="actions">
          <button className="btn primary" onClick={handleSyncNow} disabled={loading}>
            {loading ? "Проверка…" : "Проверить сейчас"}
          </button>
          <button className="btn" onClick={handleTogglePause}>
            {status.state === "paused" ? "Продолжить" : "Пауза"}
          </button>
          <button
            className="btn"
            onClick={async () => {
              try {
                await invoke("retry_failed");
                await refreshData();
              } catch (e) {
                console.warn("Retry failed error:", e);
              }
            }}
          >
            Повторить ошибки
          </button>
          <button className="btn" onClick={() => invoke("open_download_folder")}>
            Открыть папку
          </button>
        </div>
      </div>

      {status.state === "downloading" && (
        <div className="downloading-banner">
          <strong>Скачивание файлов…</strong>
          <span>{status.active_downloads} загрузок в процессе</span>
        </div>
      )}

      {(status.active_downloads_list?.length ?? 0) > 0 && (
        <div className="status-card" style={{ marginTop: 16 }}>
          <h3>Активные загрузки ({status.active_downloads_list!.length})</h3>
          <div className="active-list">
            {status.active_downloads_list!.map((dl) => {
              const pct =
                dl.total_bytes > 0
                  ? Math.min(100, Math.round((dl.downloaded_bytes / dl.total_bytes) * 100))
                  : 0;
              return (
                <div key={dl.item_key} className="active-item">
                  <div className="active-item-head">
                    <span className="active-title">{dl.title}</span>
                    <span className="active-bytes">
                      {dl.total_bytes > 0
                        ? `${fmtSize(dl.downloaded_bytes)} / ${fmtSize(dl.total_bytes)} (${pct}%)`
                        : fmtSize(dl.downloaded_bytes)}
                    </span>
                  </div>
                  <div className="progress-track">
                    <div className="progress-fill" style={{ width: `${pct}%` }} />
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}

      <div className="counters">
        <div className="counter">
          <div className="value">{status.total_items}</div>
          <div className="label">Всего в облаке</div>
        </div>
        <div className="counter">
          <div className="value ok">{status.downloaded_count}</div>
          <div className="label">Скачано</div>
        </div>
        <div className="counter">
          <div className="value wait">{status.pending_count}</div>
          <div className="label">В очереди</div>
        </div>
        <div className="counter">
          <div className="value err">{status.error_count}</div>
          <div className="label">Ошибки</div>
        </div>
        <div className="counter">
          <div className="value">{status.deleted_locally_count}</div>
          <div className="label">Удалено локально</div>
        </div>
      </div>

      <div className="recent">
        <div className="recent-tabs">
          <button
            className={`recent-tab ${activeListTab === "recent" ? "active" : ""}`}
            onClick={() => setActiveListTab("recent")}
          >
            Последние файлы
          </button>
          <button
            className={`recent-tab ${activeListTab === "errors" ? "active" : ""}`}
            onClick={() => setActiveListTab("errors")}
          >
            Ошибки ({status.error_count})
          </button>
        </div>
        <table>
          <thead>
            <tr>
              <th>Имя</th>
              <th>Размер</th>
              <th>Статус</th>
              <th>Дата</th>
              {status.error_count > 0 && <th>Ошибка</th>}
            </tr>
          </thead>
          <tbody>
            {(() => {
              const displayedItems =
                activeListTab === "recent" ? recent : errorItems;
              const showErrorCol = status.error_count > 0;
              const colSpan = showErrorCol ? 5 : 4;
              if (displayedItems.length === 0) {
                return (
                  <tr>
                    <td
                      colSpan={colSpan}
                      style={{
                        textAlign: "center",
                        color: "var(--muted)",
                        padding: 20,
                      }}
                    >
                      {activeListTab === "recent" ? "Нет файлов" : "Ошибок нет"}
                    </td>
                  </tr>
                );
              }
              return displayedItems.map((item) => (
                <tr key={item.item_key}>
                  <td>{item.title}</td>
                  <td>{fmtSize(item.size)}</td>
                  <td>
                    <span className={`item-status ${item.sync_status}`}>
                      {item.sync_status}
                    </span>
                  </td>
                  <td>{fmtDate(item.date)}</td>
                  {showErrorCol && <td>{item.error_message || "—"}</td>}
                </tr>
              ));
            })()}
          </tbody>
        </table>
      </div>
    </div>
  );
}
