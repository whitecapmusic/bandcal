export interface SmtpPreset {
  name: string;
  host: string;
  port: number;
  encryption: 'STARTTLS' | 'SSL' | 'NONE';
}

export const smtpPresets: SmtpPreset[] = [
  { name: 'Gmail', host: 'smtp.gmail.com', port: 587, encryption: 'STARTTLS' },
  {
    name: 'Outlook.com / Hotmail',
    host: 'smtp-mail.outlook.com',
    port: 587,
    encryption: 'STARTTLS',
  },
  { name: 'GMX', host: 'mail.gmx.net', port: 587, encryption: 'STARTTLS' },
  { name: 'Web.de', host: 'smtp.web.de', port: 587, encryption: 'STARTTLS' },
  { name: 'T-Online', host: 'securesmtp.t-online.de', port: 465, encryption: 'SSL' },
  { name: 'iCloud', host: 'smtp.mail.me.com', port: 587, encryption: 'STARTTLS' },
  { name: 'Yahoo', host: 'smtp.mail.yahoo.com', port: 465, encryption: 'SSL' },
  { name: 'Benutzerdefiniert', host: '', port: 587, encryption: 'STARTTLS' },
];
