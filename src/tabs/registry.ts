import StatusTab from "./StatusTab";
import SettingsTab from "./SettingsTab";

export type Tab = {
  id: string;
  label: string;
  component: React.ComponentType<any>;
};

import React from "react";

export const TABS: Tab[] = [
  { id: "status", label: "Статус", component: StatusTab },
  { id: "settings", label: "Настройки", component: SettingsTab },
];

export const DEFAULT_TAB_ID = "status";
