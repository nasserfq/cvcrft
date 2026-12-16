import { createContext, useContext } from 'react';
import type { Me } from './api';

export const Session = createContext<{ me: Me | null; setMe: (me: Me | null) => void }>({
  me: null,
  setMe: () => {},
});

export const useSession = () => useContext(Session);
