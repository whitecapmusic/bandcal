import { createHashRouter, RouterProvider } from 'react-router';
import AppShell from './components/layout/AppShell';
import Dashboard from './routes/Dashboard';
import Members from './routes/Members';
import Events from './routes/Events';
import Sperrtermine from './routes/Sperrtermine';
import Settings from './routes/Settings';

const router = createHashRouter([
  {
    path: '/',
    element: <AppShell />,
    children: [
      { index: true, element: <Dashboard /> },
      { path: 'members', element: <Members /> },
      { path: 'events', element: <Events /> },
      { path: 'calendar', element: <Events defaultView="calendar" /> },
      { path: 'blockers', element: <Sperrtermine /> },
      { path: 'settings', element: <Settings /> },
    ],
  },
]);

function App() {
  return <RouterProvider router={router} />;
}

export default App;
