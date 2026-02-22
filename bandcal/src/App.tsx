import { createHashRouter, RouterProvider } from 'react-router';
import AppShell from './components/layout/AppShell';
import Dashboard from './routes/Dashboard';
import Settings from './routes/Settings';

const router = createHashRouter([
  {
    path: '/',
    element: <AppShell />,
    children: [
      { index: true, element: <Dashboard /> },
      { path: 'settings', element: <Settings /> },
      // Phase 1: Only Dashboard and Settings are active pages.
      // Termine, Mitglieder, Sperrtermine will be added in later phases.
    ],
  },
]);

function App() {
  return <RouterProvider router={router} />;
}

export default App;
