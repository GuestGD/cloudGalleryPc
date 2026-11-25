import { useState } from "react";
import { TABS, DEFAULT_TAB_ID } from "./tabs/registry";
import "./App.css";

export default function App() {
  const [activeTab, setActiveTab] = useState<string>(DEFAULT_TAB_ID);

  const TabComponent = TABS.find((t) => t.id === activeTab)?.component;

  return (
    <div className="app">
      <aside className="sidebar">
        <div className="brand">CloudGallery</div>
        <nav className="tabs-nav">
          {TABS.map((tab) => (
            <button
              key={tab.id}
              className={`nav-btn ${activeTab === tab.id ? "active" : ""}`}
              onClick={() => setActiveTab(tab.id)}
            >
              {tab.label}
            </button>
          ))}
        </nav>
      </aside>
      <main className="content">
        {TabComponent ? <TabComponent /> : <div>Вкладка не найдена</div>}
      </main>
    </div>
  );
}

