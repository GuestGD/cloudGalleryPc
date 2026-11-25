import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Status = {
  state: string;
  total_items: number;
  downloaded_count: number;
  pending_count: number;
  deleted_locally_count: number;
  error_count: number;
  active_downloads: number;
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
      const s = (await invoke("get_status")) as Status;
      setStatus(s);
      const items = (await invoke("get_recent_items", { limit: 50 })) as RecentItem[];
      setRecent(items);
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
      alert("Ошибка запуска синхронизации: " + String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    const init = async () => {
      await refreshData();
      const un = await listen<Status>("sync:status", (event) => {
        setStatus(event.payload);
      });
      return () => {
        un();
      };
    };
    init();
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
          <button className="btn" onClick={() => invoke(status.state === "paused" ? "resume_sync" : "pause_sync")}>
            {status.state === "paused" ? "Продолжить" : "Пауза"}
          </button>
          <button className="btn" onClick={() => invoke("retry_failed")}>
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

      {status.active_downloads > 0 && (
        <div className="status-card" style={{ marginTop: 16 }}>
          <h3>Активные загрузки</h3>
          <div style={{ color: "var(--muted)", fontSize: "0.9rem" }}>
            {status.active_downloads} файл(ов) скачивается в данный момент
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
        <h3>Последние файлы</h3>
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
            {recent.map((item) => (
              <tr key={item.item_key}>
                <td>{item.title}</td>
                <td>{fmtSize(item.size)}</td>
                <td>
                  <span className={`item-status ${item.sync_status}`}>{item.sync_status}</span>
                </td>
                <td>{fmtDate(item.date)}</td>
                {status.error_count > 0 && item.error_message && <td>{item.error_message}</td>}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
