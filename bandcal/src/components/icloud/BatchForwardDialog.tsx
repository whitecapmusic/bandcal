import { type ICloudEvent } from '@/lib/api';

interface BatchForwardDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  events: ICloudEvent[];
  onForwarded: () => void;
}

// Stub — will be fully implemented in Task 2
export function BatchForwardDialog(_props: BatchForwardDialogProps) {
  if (!_props.open) return null;
  return null;
}
