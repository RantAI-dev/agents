import { Icon, SelectMenu } from "@rantai/ui";
import { MODEL_OPTIONS, type ModelOption } from "./data";

export interface ModelPickerProps {
  value: string;
  onChange: (id: string) => void;
  options?: readonly ModelOption[];
}

export function ModelPicker({ value, onChange, options = MODEL_OPTIONS }: ModelPickerProps) {
  const current = options.find((o) => o.id === value) ?? options[0];
  return (
    <SelectMenu
      variant="inline"
      align="end"
      className="picker"
      ariaLabel={`Model: ${current?.label ?? "Auto"}`}
      value={value}
      options={options.map((o) => ({ value: o.id, label: o.label, hint: o.hint }))}
      display={
        <span className="picker__label">
          <Icon name="sparkle" size={14} />
          <span>{current?.label ?? "Auto"}</span>
        </span>
      }
      onChange={onChange}
    />
  );
}
