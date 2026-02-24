import { type ICloudEvent } from '@/lib/api';

interface ImportCalendarViewProps {
  events: ICloudEvent[];
  selectedIds: Set<number>;
  onToggleSelect: (id: number) => void;
  onForwardSingle: (event: ICloudEvent) => void;
}

// Stub — full implementation in Task 2
export function ImportCalendarView(_props: ImportCalendarViewProps) {
  return <div>Calendar view placeholder</div>;
}
