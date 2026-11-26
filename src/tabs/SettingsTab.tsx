import { useState, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { isEnabled, enable, disable } from "@tauri-apps/plugin-autostart";

type Settings = {
  download_dir: string;
  group_id: string;
  peer_id: string;
  interval_minutes: number;
  max_concurrent_downloads: number;
  start_minimized: boolean;
  redownload_deleted_locally: boolean;
  organize_mode: string;
  has_token: boolean;
};

type PreviewResult = {
  group_name: string;
  is_closed: boolean;
  peer_label: string;
};

export default function SettingsTab() {
  const [s, setS] = useState<Settings>({
    download_dir: "",
    group_id: "",
    peer_id: "",
    interval_minutes: 10,
    max_concurrent_downloads: 2,
    start_minimized: false,
    redownload_deleted_locally: false,
    organize_mode: "flat",
    has_token: false,
  });
  const [token, setToken] = useState("");
  const [preview, setPreview] = useState<PreviewResult | null>(null);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState<{ text: string; kind: "ok" | "err" } | null>(null);
  const [autostart, setAutostart] = useState(false);

  useEffect(() => {
    invoke("get_settings").then((st: unknown) => setS(st as Settings));
    // Загрузить текущее состояние автозапуска.
    isEnabled().then((enabled: boolean) => setAutostart(enabled)).catch(() => {});
  }, []);

  const pickFolder = async () => {
    const sel = await open({ directory: true, multiple: false });
    if (typeof sel === "string" && sel) {
      setS((prev) => ({ ...prev, download_dir: sel }));
    }
  };

  const handleSave = async () => {
    setMessage(null);
    try {
      const cleanToken = token.trim();
      const prev = await invoke("preview_vk_connection", {
        vkToken: cleanToken ? cleanToken : null,
        groupId: s.group_id,
        peerId: s.peer_id,
      }) as PreviewResult;
      setPreview(prev);
      setConfirmOpen(true);
    } catch (e: any) {
      setMessage({ text: e.message || String(e), kind: "err" });
    }
  };

  const toggleAutostart = async () => {
    try {
      if (autostart) {
        await disable();
      } else {
        await enable();
      }
      setAutostart(!autostart);
    } catch (e: any) {
      setMessage({ text: e.message || String(e), kind: "err" });
    }
  };

  const doSave = async () => {
    setSaving(true);
    try {
      // Передаём токен в save_settings только если поле не пустое —
      // иначе старый токен в keyring не затрётся.
      const cleanToken = token.trim();
      await invoke("save_settings", {
        input: s,
        vkToken: cleanToken ? cleanToken : null,
      });
      setMessage({ text: "Настройки сохранены", kind: "ok" });
      setConfirmOpen(false);
    } catch (e: any) {
      setMessage({ text: e.message || String(e), kind: "err" });
    } finally {
      setSaving(false);
    }
  };
  const intervalOptions = [0, 5, 10, 30, 60];

  return (
    <div className="tab-pane settings-pane">
      <h2>Настройки</h2>

      <div className="form-section">
        <h3>Папка загрузок</h3>
        <div className="form-row">
          <input
            className="input"
            value={s.download_dir}
            onChange={(e) => setS((prev) => ({ ...prev, download_dir: e.target.value }))}
            placeholder="Выберите папку…"
          />
          <button className="btn" onClick={pickFolder}>Выбрать папку</button>
        </div>
      </div>

      <div className="form-section">
        <h3>VK подключение</h3>
        <div className="form-row">
          <input
            className="input"
            type="password"
            value={token}
            onChange={(e) => setToken(e.target.value)}
            placeholder={
              s.has_token
                ? "•••••••• (токен сохранён — оставьте пустым, чтобы не менять)"
                : "VK_TOKEN (сервисный ключ доступа)"
            }
          />
          {s.has_token && (
            <span className="token-ok">✓ Токен сохранён в системном хранилище Windows</span>
          )}
        </div>
        <div className="form-row">
          <input
            className="input"
            value={s.group_id}
            onChange={(e) =>
              setS((prev) => ({ ...prev, group_id: e.target.value.replace(/\D/g, "") }))
            }
            placeholder="GROUP_ID (цифры)"
          />
          <input
            className="input"
            value={s.peer_id}
            onChange={(e) =>
              setS((prev) => ({ ...prev, peer_id: e.target.value.replace(/\D/g, "") }))
            }
            placeholder="ID пользователя (peer_id, только цифры)"
          />
        </div>
        <p className="hint">
          peer_id обязателен — автоподбор не выполняется. Укажите получателя вручную.
        </p>
      </div>

      <div className="form-section">
        <h3>Автосинхронизация</h3>
        <div className="form-row">
          <label>Интервал:</label>
          <select
            className="input"
            value={s.interval_minutes}
            onChange={(e) =>
              setS((prev) => ({ ...prev, interval_minutes: Number(e.target.value) }))
            }
          >
            {intervalOptions.map((m) => (
              <option key={m} value={m}>
                {m === 0 ? "Только вручную" : m + " мин"}
              </option>
            ))}
          </select>
          <label>Потоков скачивания (1-4):</label>
          <select
            className="input"
            value={s.max_concurrent_downloads}
            onChange={(e) =>
              setS((prev) => ({ ...prev, max_concurrent_downloads: Number(e.target.value) }))
            }
          >
            {[1, 2, 3, 4].map((n) => (
              <option key={n} value={n}>{n}</option>
            ))}
          </select>
        </div>
        <div className="form-row">
          <label className="checkbox-label">
            <input
              type="checkbox"
              checked={!s.redownload_deleted_locally}
              onChange={(e) =>
                setS((prev) => ({ ...prev, redownload_deleted_locally: !e.target.checked }))
              }
            />
            Не докачивать удалённые с ПК вручную
          </label>
          <label className="checkbox-label">
            <input
              type="checkbox"
              checked={s.start_minimized}
              onChange={(e) =>
                setS((prev) => ({ ...prev, start_minimized: e.target.checked }))
              }
            />
            {"Сворачивать в трей при запуске/закрытии"}
          </label>
          <label className="checkbox-label">
            <input
              type="checkbox"
              checked={autostart}
              onChange={toggleAutostart}
            />
            {"Автозапуск с Windows"}
          </label>
        </div>
      </div>

      <div className="form-section">
        <h3>Режим хранения файлов</h3>
        <div className="form-row">
          <label>Организация папок:</label>
          <select
            className="input"
            value={s.organize_mode}
            onChange={(e) =>
              setS((prev) => ({ ...prev, organize_mode: e.target.value }))
            }
          >
            <option value="flat">Все в одной папке</option>
            <option value="by_dir_date">
              По папкам и годам (Camera/y2025)
            </option>
          </select>
          <p className="hint">
            «flat» — все файлы в одной папке. «by_dir_date» —
            <b>&lt;папка_источника&gt;/&lt;yГГГГ&gt;/&lt;файл&gt;</b>
            (например, Camera/y2025/IMG_1234.jpg). Папка берётся из тега
            #dir_имя, год — из тега #yГГГГ, иначе из #dГГГГ_ММ или по дате файла.
          </p>
        </div>
      </div>

      <div className="form-actions">
        <button className="btn primary" disabled={saving} onClick={handleSave}>
          {saving ? "Сохранение…" : "Проверить и сохранить"}
        </button>
        {s.group_id && s.peer_id && (
          <button className="btn" onClick={() => invoke("save_settings", { input: s, vkToken: null })}>
            Сохранить без проверки VK
          </button>
        )}
      </div>

      {preview && confirmOpen && (
        <div className="confirm-modal">
          <div className="confirm-card">
            <h3>Подтверждение подключения</h3>
            <p>
              Сообщество: <b>{preview.group_name}</b>{" "}
              {preview.is_closed ? "(закрытое)" : "(открытое)"}
            </p>
            <p>Получатель: <b>{preview.peer_label}</b></p>
            {!preview.is_closed && (
              <p className="warn">
                ⚠️ Сообщество открытое: загруженные документы видны в разделе Документы сообщества по ссылке.
              </p>
            )}
            <div className="confirm-actions">
              <button className="btn" onClick={() => setConfirmOpen(false)}>
                Отмена
              </button>
              <button className="btn primary" onClick={doSave}>
                Сохранить
              </button>
            </div>
          </div>
        </div>
      )}

      {message && (
        <div className={`alert alert-${message.kind}`}>{message.text}</div>
      )}
    </div>
  );
}
